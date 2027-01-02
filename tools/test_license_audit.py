"""Black-box tests and standalone sample runs. No network or registry needed."""

import argparse
from contextlib import contextmanager
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

TOOLS = Path(__file__).resolve().parent
AUDIT = TOOLS / "license_audit.py"
ROOT = TOOLS.parent
TARGETS = ("energon-cli", "energon-mcp", "energon-gpu", "workspace")
SHADER = "crates/gpu/shaders/probe.wgsl"
DUAL = "MIT OR Apache-2.0"
CASES = {
    "positive": ("leaf", DUAL),
    "unknown": ("leaf", "LicenseRef-Unknown"),
    "forbidden": ("builder", "GPL-3.0-only"),
    "missing": ("direct", None),
    "and": ("leaf", "MIT AND MPL-2.0"),
    "unregistered": ("shader", None),
    "shader-forbidden": ("shader", "CC-BY-NC-4.0"),
    "shader-missing": ("shader", ""),
}


def write(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(data, encoding="utf-8")


@contextmanager
def fixture(change="leaf", expression=DUAL, leaf_name="leaf", leaf_links=None):
    """Generate real locked crates. Keep samples outside the production scan."""
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        write(root / "Cargo.toml", """
[workspace]
resolver = "3"
members = ["crates/*"]
exclude = ["vendor"]
""")
        (root / "tools").mkdir()
        shutil.copy(TOOLS / "license-policy.json", root / "tools")

        def package(path, name, license_id, deps="", links=None):
            value = expression if name == change else license_id
            license_line = f'license = "{value}"' if value is not None else ""
            links_line = f'links = "{links}"' if links is not None else ""
            write(root / path / "Cargo.toml", f"""
[package]
name = "{name}"
version = "0.1.0"
edition = "2024"
publish = false
{license_line}
{links_line}
{deps}
""")
            write(root / path / "src/lib.rs", "pub fn probe() {}\n")
            if links is not None:
                write(root / path / "build.rs", "fn main() {}\n")

        package("crates/cli", "energon-cli", None)
        package("crates/mcp", "energon-mcp", None)
        package("crates/gpu", "energon-gpu", None, """
[dependencies]
renamed = { package = "direct", path = "../../vendor/direct" }
[build-dependencies]
builder = { path = "../../vendor/builder" }
""")
        write(root / "crates/gpu/build.rs", "fn main() { builder::probe(); }\n")
        package("vendor/direct", "direct", "ISC", f"""
[dependencies]
leaf = {{ package = "{leaf_name}", path = "../leaf" }}
""")
        package("vendor/leaf", leaf_name, DUAL, links=leaf_links)
        package("vendor/builder", "builder", "BSD-2-Clause", """
[dependencies]
helper = { path = "../helper" }
""")
        package("vendor/helper", "helper", "Zlib")
        write(root / SHADER, "@compute @workgroup_size(1) fn main() {}\n")
        entry = {
            "source": "M0-A2 synthetic fixture",
            "license": expression if change == "shader" else "Apache-2.0 OR MIT",
            "sha256": hashlib.sha256((root / SHADER).read_bytes()).hexdigest(),
        }
        shaders = {} if entry["license"] is None else {SHADER: entry}
        write(root / "tools/shaders.json", json.dumps(shaders))
        subprocess.run(["cargo", "generate-lockfile", "--offline", "-q"], cwd=root, check=True)
        yield root


def invoke(root, target, **options):
    return subprocess.run([sys.executable, AUDIT, target], cwd=root, **options)


class AuditTests(unittest.TestCase):
    def audit(self, root, target="energon-gpu", error=None, location=None):
        result = invoke(root, target, capture_output=True)
        stderr = result.stderr.decode()
        self.assertEqual(result.returncode, 1 if error else 0, stderr)
        report = json.loads(result.stdout)
        self.assertIs(report["passed"], error is None)
        self.assertEqual(report["target"], target)
        if error:
            self.assertIn(f"{target}: {location}: {error}", stderr)
            failures = [r for r in report["packages"] + report["shaders"] if "error" in r]
            self.assertEqual(len(failures), 1)
            self.assertEqual(failures[0]["error"], error)
            self.assertEqual(failures[0].get("id") or failures[0]["path"], location)
        return result.stdout

    def test_repeatable_and_scoped(self):
        with fixture() as one, fixture() as two:
            for target in TARGETS:
                with self.subTest(target=target):
                    output = self.audit(one, target)
                    self.assertEqual(output, self.audit(two, target))
                    self.assertNotIn(str(one).encode(), output)
                    report = json.loads(output)
                    packages = {pkg["name"]: pkg for pkg in report["packages"]}
                    if target in TARGETS[:2]:
                        self.assertEqual(list(packages), [target])
                        self.assertEqual(report["shaders"], [])
                        continue
                    self.assertEqual(packages["direct"]["roles"], ["direct"])
                    self.assertEqual(packages["leaf"]["roles"], ["transitive"])
                    self.assertEqual(packages["builder"]["roles"], ["build", "direct"])
                    self.assertEqual(packages["helper"]["roles"], ["build", "transitive"])
                    self.assertTrue(any(edge["kind"] == "build" for edge in report["edges"]))
                    self.assertEqual(packages["leaf"]["declared"], DUAL)
                    self.assertEqual(report["shaders"][0]["path"], SHADER)
                    for item in (packages["leaf"], report["shaders"][0]):
                        self.assertEqual(item["selected"], "MIT")
                        self.assertEqual(item["reason"], report["policy"]["or_reason"])

    def test_rejections(self):
        errors = {
            "unknown": "forbidden or unknown license",
            "forbidden": "forbidden or unknown license",
            "missing": "missing license",
            "and": "forbidden or unknown license",
            "unregistered": "unregistered shader",
            "shader-forbidden": "forbidden or unknown license",
            "shader-missing": "missing license",
        }
        for case, error in errors.items():
            name, expression = CASES[case]
            location = SHADER if name == "shader" else f"{name}@0.1.0#vendor/{name}/Cargo.toml"
            with self.subTest(case=case), fixture(name, expression) as root:
                for target in ("energon-gpu", "workspace"):
                    self.audit(root, target, error, location)
                self.audit(root, "energon-cli")

    def test_new_member_is_not_trusted(self):
        with fixture() as root:
            write(root / "crates/extra/Cargo.toml",
                  '[package]\nname="energon-extra"\nversion="0.1.0"\npublish=false\n')
            write(root / "crates/extra/src/lib.rs", "")
            subprocess.run(["cargo", "generate-lockfile", "--offline", "-q"], cwd=root, check=True)
            self.audit(root, "workspace", "missing license",
                       "energon-extra@0.1.0#crates/extra/Cargo.toml")

    def test_private_package_cannot_override_license(self):
        with fixture("energon-cli", "GPL-3.0-only") as root:
            self.audit(root, "energon-cli", "forbidden or unknown license",
                       "energon-cli@0.1.0#crates/cli/Cargo.toml")
            self.audit(root, "energon-mcp")

    def test_lock_and_policy_fail_closed(self):
        with fixture() as root:
            lock = root / "Cargo.lock"
            lock.unlink()
            result = invoke(root, "workspace", capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(b"--locked", result.stderr)
            self.assertFalse(lock.exists())
            policy = root / "tools/license-policy.json"
            data = json.loads(policy.read_bytes())
            data["dual_license"]["selected"] = "Apache-2.0"
            write(policy, json.dumps(data))
            result = invoke(root, "workspace", capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(b"dual_license conflicts", result.stderr)

    def test_actual_shader_inventory(self):
        with fixture() as root:
            write(root / "assets/probe.METAL", "// test")
            self.audit(root, "energon-cli", "unregistered shader", "assets/probe.METAL")
            (root / "assets/probe.METAL").unlink()
            write(root / SHADER, "// changed")
            self.audit(root, "workspace", "shader sha256 mismatch", SHADER)
            (root / SHADER).unlink()
            self.audit(root, "workspace", "registered shader not found", SHADER)

    def test_reserved_with_rejects_entire_expression(self):
        expressions = ("MIT OR WITH", "WITH OR MIT", "MIT OR (WITH)",
                       "(WITH AND Apache-2.0) OR MIT")
        for kind, location in (("leaf", "leaf@0.1.0#vendor/leaf/Cargo.toml"), ("shader", SHADER)):
            for expression in expressions:
                with self.subTest(kind=kind, expression=expression), fixture(kind, expression) as root:
                    output = self.audit(root, error="invalid or unsupported license expression",
                                        location=location)
                    report = json.loads(output)
                    item = next(r for r in report["packages"] + report["shaders"] if "error" in r)
                    self.assertEqual(item["declared"], expression)
                    self.assertIsNone(item["selected"])

    def test_legacy_cargo_license_is_scoped_and_pinned(self):
        from license_audit import package_decision
        with tempfile.TemporaryDirectory() as tmp:
            pkg = dict(license="Apache-2.0/MIT", manifest_path=str(Path(tmp, "Cargo.toml")))
            path = Path(tmp, "LICENSE-MIT")
            write(path, "fixture")
            digest = hashlib.sha256(path.read_bytes()).hexdigest()
            policy = dict(legacy_cargo_mit_sha256={"reviewed": digest},
                          allow_in_preference_order=["MIT"])
            self.assertIn("error", package_decision("other", pkg, policy))
            self.assertEqual(package_decision("reviewed", pkg, policy)["selected"], "MIT")
            write(path, "changed")
            self.assertIn("error", package_decision("reviewed", pkg, policy))
            path.unlink()
            self.assertIn("error", package_decision("reviewed", pkg, policy))

    def test_license_rules(self):
        allowed = ("MIT", "Apache-2.0", "BSD-2-Clause", "BSD-3-Clause", "ISC",
                   "Zlib", "Unicode-3.0", "Unlicense", "CC0-1.0")
        expressions = {
            " AND ".join(allowed): " AND ".join(allowed),
            "GPL-2.0-only OR ISC": "ISC",
            "LicenseRef-WITH-Probe OR MIT": "MIT",
            "MIT OR ISC AND MPL-2.0": "MIT",
            "(MIT OR ISC) AND (GPL-3.0-only OR Zlib)": "MIT AND Zlib",
            "(MIT AND MPL-2.0) OR Apache-2.0": "Apache-2.0",
        }
        for expression, expected in expressions.items():
            with self.subTest(expression=expression), fixture("leaf", expression) as root:
                report = json.loads(self.audit(root))
                leaf = next(p for p in report["packages"] if p["name"] == "leaf")
                self.assertEqual(leaf["selected"], expected)
        denied = ("GPL-2.0-only", "AGPL-3.0-only", "LGPL-2.1-or-later",
                  "MPL-2.0", "Non-Commercial", "NonCommercial", "CC-BY-NC-4.0",
                  "Foo-NC-License", "NONE", "NOASSERTION", "UNLICENSED", "Proprietary",
                  "(MIT OR Apache-2.0) AND LicenseRef-Unknown", "LicenseRef-WITH-Probe")
        invalid = ("MIT OR", "MIT OR (ISC", "MIT WITH unknown", "MIT/Apache-2.0",
                   "MIT OR (Apache-2.0 WITH LLVM-exception)")
        for expression in denied + invalid:
            with self.subTest(expression=expression), fixture("leaf", expression) as root:
                error = ("invalid or unsupported license expression" if expression in invalid
                         else "forbidden or unknown license")
                self.audit(root, "energon-gpu", error, "leaf@0.1.0#vendor/leaf/Cargo.toml")

        with fixture("leaf", "GPL-3.0-only OR MIT") as root:
            report = json.loads(self.audit(root))
            leaf = next(p for p in report["packages"] if p["name"] == "leaf")
            self.assertEqual(leaf["selected"], "MIT")
        with fixture("leaf", "(MIT OR Apache-2.0) AND GPL-3.0-only") as root:
            self.audit(root, error="forbidden or unknown license",
                       location="leaf@0.1.0#vendor/leaf/Cargo.toml")

    def test_hard_deny_package_names_and_links(self):
        denied_names = ("gurobi", "quadwild-bimdf", "cgal", "mmg", "cplex", "mosek")
        for name in denied_names:
            with self.subTest(package=name), fixture(name, DUAL, leaf_name=name) as root:
                result = invoke(root, "energon-gpu", capture_output=True)
                self.assertEqual(result.returncode, 1, result.stderr.decode())
                report = json.loads(result.stdout)
                failures = [item for item in report["packages"] if "error" in item]
                self.assertEqual(len(failures), 1)
                self.assertEqual(failures[0]["name"], name)
                self.assertEqual(failures[0]["error"],
                                 f"forbidden package or links feature (package: {name})")

        for link in denied_names:
            with self.subTest(links=link), fixture(leaf_links=link) as root:
                result = invoke(root, "energon-gpu", capture_output=True)
                self.assertEqual(result.returncode, 1, result.stderr.decode())
                report = json.loads(result.stdout)
                failures = [item for item in report["packages"] if "error" in item]
                self.assertEqual(len(failures), 1)
                self.assertEqual(failures[0]["name"], "leaf")
                self.assertEqual(failures[0]["error"],
                                 f"forbidden package or links feature (links: {link})")

        with fixture("cgalaxy", DUAL, leaf_name="cgalaxy") as root:
            self.audit(root)


if __name__ == "__main__":
    if "--case" in sys.argv:
        parser = argparse.ArgumentParser()
        parser.add_argument("--case", choices=CASES, required=True)
        parser.add_argument("target", choices=TARGETS, nargs="?", default="energon-gpu")
        args = parser.parse_args()
        with fixture(*CASES[args.case]) as directory:
            sys.exit(invoke(directory, args.target).returncode)
    unittest.main()
