"""Offline M0-A2 license inventory. Run from the Cargo workspace root."""

import argparse
from collections import defaultdict, deque
from fnmatch import fnmatchcase
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys

TARGETS = ("energon-cli", "energon-mcp", "energon-gpu", "workspace")
SHADERS = set("""
    .wgsl .glsl .vert .frag .comp .geom .tesc .tese .mesh .task
    .rgen .rint .rahit .rchit .rmiss .rcall .vs .fs .ps .glslinc
    .hlsl .hlsli .metal .metallib .msl .spv .spirv .spvasm .slang .shader .dxil
""".split())


def _normalized_tokens(value):
    """Return lowercase package/link tokens with Cargo separators normalized."""
    if not isinstance(value, str):
        return ()
    return tuple(token for token in re.split(r"[-_]+", value.lower()) if token)


def forbidden_package_feature(name, links, policy):
    """Return a hard-deny error for a prohibited package name or native link."""
    denied = policy.get("hard_deny_packages", ())
    for field, value in (("package", name), ("links", links)):
        tokens = _normalized_tokens(value)
        for candidate in denied:
            needle = _normalized_tokens(candidate)
            if not needle:
                continue
            # Match a complete token sequence, allowing ordinary Cargo name
            # prefixes and suffixes such as `gurobi-sys` or `mmg-wrapper`.
            if any(tokens[index:index + len(needle)] == needle
                   for index in range(len(tokens) - len(needle) + 1)):
                return f"forbidden package or links feature ({field}: {value})"
    return None


def hard_denied_license(name, policy):
    """Recognize explicit hard-deny SPDX values before allowlist selection."""
    if not isinstance(name, str):
        return False
    value = name.strip()
    upper = value.upper()
    unknown = {str(item).strip().upper()
               for item in policy.get("hard_deny_unknown_values", ())}
    if upper in unknown:
        return True
    families = policy.get("hard_deny_license_families", ())
    if any(fnmatchcase(upper, str(pattern).upper())
           or upper == str(pattern).upper().rstrip("-*") for pattern in families):
        return True
    noncommercial = policy.get("hard_deny_noncommercial_patterns", ())
    if any(fnmatchcase(upper, str(pattern).upper()) for pattern in noncommercial):
        return True
    return False


def unique_object(pairs):
    obj = {}
    for key, value in pairs:
        if key in obj:
            raise ValueError(f"duplicate configuration key: {key}")
        obj[key] = value
    return obj


def config(name):
    data = json.loads(Path("tools", name).read_text(encoding="utf-8"),
                      object_pairs_hook=unique_object)
    if not isinstance(data, dict):
        raise ValueError(f"{name}: expected a JSON object")
    return data


def decision(expression, policy):
    """Parse the entire expression, including branches we will not select."""
    result = {"declared": expression, "selected": None}
    if not isinstance(expression, str) or not expression.strip():
        return dict(result, error="missing license")
    order = policy["allow_in_preference_order"]
    tokens = expression.replace("(", " ( ").replace(")", " ) ").split()
    stream = iter(tokens)
    token = next(stream, None)

    def accept(expected):
        nonlocal token
        if token != expected:
            return False
        token = next(stream, None)
        return True

    def atom():
        if accept("("):
            value = alternatives()
            if not accept(")"):
                raise ValueError
            return value
        name = token
        # WITH is reserved even though we do not support license exceptions.
        if name in (None, "AND", "OR", "WITH"):
            raise ValueError
        if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9.-]*\+?", name):
            raise ValueError
        accept(name)
        return {name} if name in order and not hard_denied_license(name, policy) else set()

    def conjunction():
        value = atom()
        while accept("AND"):
            other = atom()
            value = value | other if value and other else set()
        return value

    def alternatives():
        branches = [conjunction()]
        while accept("OR"):
            branches.append(conjunction())
        # Compare the complete sets of obligations by configured rank.
        return min(filter(bool, branches), default=set(),
                   key=lambda branch: sorted(map(order.index, branch)))

    try:
        selected = alternatives()
        if token is not None:
            raise ValueError
    except (ValueError, RecursionError):
        return dict(result, error="invalid or unsupported license expression")
    if not selected:
        return dict(result, error="forbidden or unknown license")
    result["selected"] = " AND ".join(sorted(selected, key=order.index))
    result["reason"] = policy["or_reason"] if "OR" in tokens else "all terms allowlisted"
    return result


def load_policy():
    policy = config("license-policy.json")
    order = policy["allow_in_preference_order"]
    if (not isinstance(order, list) or not all(isinstance(s, str) and s for s in order)
            or len(set(order)) != len(order) or not isinstance(policy["private_packages"], dict)
            or not isinstance(policy["or_reason"], str) or not policy["or_reason"].strip()
            or not isinstance(policy.get("hard_deny_packages"), list)
            or not all(isinstance(s, str) and s for s in policy["hard_deny_packages"])
            or len(set(policy["hard_deny_packages"])) != len(policy["hard_deny_packages"])
            or not isinstance(policy.get("hard_deny_license_families"), list)
            or not isinstance(policy.get("hard_deny_noncommercial_patterns"), list)
            or not isinstance(policy.get("hard_deny_unknown_values"), list)):
        raise ValueError("invalid license policy")
    dual = policy["dual_license"]
    choice = decision(dual["declared"], policy)
    if not choice["selected"] or choice["selected"] != dual["selected"]:
        raise ValueError("dual_license conflicts with license preference order")
    return policy


def reachable(roots, nodes, labels):
    # A package can be reached both normally and via a build dependency.
    # Visit each context once, even when dev-dependencies introduce cycles.
    roles = defaultdict(set)
    edges = set()
    queue = deque()
    for key in roots:
        roles[key].add("root")
        queue.append((key, True, False))
    seen = set()
    while queue:
        key, at_root, building = state = queue.popleft()
        if state in seen:
            continue
        seen.add(state)
        for dep in nodes[key]["deps"]:
            child = dep["pkg"]
            for edge in dep["dep_kinds"]:
                kind = edge["kind"] or "normal"
                edges.add((labels[key], labels[child], kind, edge["target"] or ""))
                roles[child].add("direct" if at_root else "transitive")
                in_build = building or kind == "build"
                if in_build:
                    roles[child].add("build")
                queue.append((child, False, in_build))
    dependencies = [dict(parent=a, dependency=b, kind=k, platform=p or None)
                    for a, b, k, p in sorted(edges)]
    return roles, dependencies


def package_decision(label, pkg, policy):
    # Only the two reviewed registry artifacts use Cargo's deprecated slash
    # notation. Never reinterpret arbitrary SPDX, local packages or shaders.
    expected = policy.get("legacy_cargo_mit_sha256", {}).get(label)
    if not expected or pkg["license"] != "Apache-2.0/MIT":
        return decision(pkg["license"], policy)
    path = Path(pkg["manifest_path"]).with_name("LICENSE-MIT")
    if (path.is_symlink() or not path.is_file()
            or hashlib.sha256(path.read_bytes()).hexdigest() != expected):
        return dict(declared=pkg["license"], selected=None, error="MIT text mismatch")
    result = decision("MIT", policy)
    result.update(declared=pkg["license"], license_sha256=expected,
                  reason="reviewed legacy Cargo dual license, verified LICENSE-MIT")
    return result


def cargo_graph(target, policy):
    raw = subprocess.check_output([
        "cargo", "metadata", "--locked", "--offline", "--format-version", "1",
        "--all-features",
    ])
    data = json.loads(raw)
    if Path(data["workspace_root"]).resolve() != Path.cwd():
        raise ValueError("run at the Cargo workspace root")
    members = set(data["workspace_members"])
    packages = {pkg["id"]: pkg for pkg in data["packages"]}
    nodes = {node["id"]: node for node in data["resolve"]["nodes"]}
    roots = members
    if target != "workspace":
        roots = {key for key in members if packages[key]["name"] == target}
        if len(roots) != 1:
            raise ValueError(f"expected one workspace member named {target}")

    # Cargo IDs are opaque and can contain checkout paths. Keep them internal.
    sources = {key: pkg["source"] or Path(os.path.relpath(pkg["manifest_path"])).as_posix()
               for key, pkg in packages.items()}
    labels = {key: f"{pkg['name']}@{pkg['version']}#{sources[key]}"
              for key, pkg in packages.items()}
    roles, dependencies = reachable(roots, nodes, labels)
    records = []
    for key in sorted(roles, key=labels.get):
        pkg = packages[key]
        item = {
            "id": labels[key], "name": pkg["name"], "version": pkg["version"],
            "source": sources[key],
            "workspace_member": key in members, "roles": sorted(roles[key]),
            "links": pkg["links"], "features": sorted(nodes[key]["features"]),
        }
        private = (item["workspace_member"] and pkg["source"] is None
                   and pkg["publish"] == []
                   and policy["private_packages"].get(item["source"]) == pkg["name"])
        if private and pkg["license"] is None and pkg["license_file"] is None:
            item.update(declared=None, selected=None, reason="private Energon source (A1)")
        else:
            item.update(package_decision(labels[key], pkg, policy))
        item_error = forbidden_package_feature(item["name"], item["links"], policy)
        if item_error:
            item["error"] = item_error
        records.append(item)
    owners = {Path(pkg["manifest_path"]).parent: labels[key]
              for key, pkg in packages.items()}
    return owners, records, dependencies


def walk_files(directory):
    def abort(error):
        raise error

    target = Path.cwd() / "target"
    for base, dirs, files in os.walk(directory, onerror=abort):
        for name in list(dirs):
            path = Path(base, name)
            if name == ".git" or path == target:
                dirs.remove(name)
            elif path.is_symlink():
                raise ValueError(f"cannot verify symlink directory: {path}")
        for name in files:
            if Path(name).suffix.lower() in SHADERS:
                yield Path(base, name)


def shader_licenses(owners, records, policy, registry):
    root = Path.cwd()
    active = {item["id"] for item in records}
    # Discover files independently of the register, including cached dependencies.
    # Non-package files are shared. Registry/Git sources use stable Cargo labels.
    directories = [root] + [p for p in owners if not p.is_relative_to(root)
                            or p.is_relative_to(root / "target")]
    prefixes = {p: (p.relative_to(root).as_posix() if p.is_relative_to(root) else label)
                for p, label in owners.items()}
    deepest_first = sorted(prefixes, key=lambda p: len(p.parts), reverse=True)

    def owner_of(name):
        for directory in deepest_first:
            if name.startswith(prefixes[directory] + "/"):
                return owners[directory]
        return None

    discovered = {}
    for directory in directories:
        if directory != root and owners[directory] not in active:
            continue
        for path in walk_files(directory):
            if path.is_relative_to(root):
                name = path.relative_to(root).as_posix()
            else:
                name = prefixes[directory] + "/" + path.relative_to(directory).as_posix()
            discovered[name] = path

    shaders = []
    for name in sorted(discovered.keys() | registry.keys()):
        owner = owner_of(name)
        if owner is not None and owner not in active:
            continue
        if name not in discovered:
            shaders.append(dict(path=name, error="registered shader not found"))
            continue
        path = discovered[name]
        item = dict(path=name, owner=owner)
        shaders.append(item)
        if path.is_symlink() or not path.is_file():
            item["error"] = "expected a regular shader file"
            continue
        item["sha256"] = hashlib.sha256(path.read_bytes()).hexdigest()
        if name not in registry:
            item["error"] = "unregistered shader"
            continue
        entry = registry[name]
        if not isinstance(entry, dict):
            raise ValueError(f"{name}: invalid shader record")
        item.update(decision(entry.get("license"), policy))
        item["source"] = entry.get("source")
        if not isinstance(item["source"], str) or not item["source"].strip():
            item.setdefault("error", "missing shader source")
        if entry.get("sha256") != item["sha256"]:
            item.setdefault("error", "shader sha256 mismatch")
    return shaders


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("target", choices=TARGETS)
    target = parser.parse_args().target
    policy = load_policy()
    owners, records, edges = cargo_graph(target, policy)
    shaders = shader_licenses(owners, records, policy, config("shaders.json"))
    failures = [item for item in records + shaders if "error" in item]
    report = dict(schema=1, target=target, policy=policy, packages=records,
                  edges=edges, shaders=shaders, passed=not failures)
    print(json.dumps(report, sort_keys=True, indent=2, ensure_ascii=False))
    for item in failures:
        location = item.get("id") or item["path"]
        print(f"{target}: {location}: {item['error']} ({item.get('declared')!r})",
              file=sys.stderr)
    return int(bool(failures))


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError, KeyError, TypeError, subprocess.CalledProcessError) as exc:
        sys.exit(f"audit failed: {exc}")
