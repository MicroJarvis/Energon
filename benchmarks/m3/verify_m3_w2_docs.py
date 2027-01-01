#!/usr/bin/env python3
"""Run the trusted W2 guide in an empty directory and check its wire and disk evidence."""

import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
from urllib.parse import unquote, urlsplit

ROOT = Path(__file__).resolve().parents[2]
PROTOCOL = "docs/03-agent-protocol-v1.md"
GUIDE = "docs/07-usage.md"
MIGRATION = "docs/09-migration.md"
DOCUMENTS = ("README.md", PROTOCOL, GUIDE, "docs/08-limits-and-metrics.md", MIGRATION)
ROUTES = ("cli-json", "cli-pipe", "mcp-json", "mcp-pipe")
EXPECTED_PACKAGE_VERSION = "1.0.1"


def require(condition, message):
    if not condition:
        raise ValueError(message)


def check_document(path, text):
    for prefix in ("/" + "Users/", "/private/" + "tmp/"):
        require(prefix not in unquote(text), f"{path.name}: local path")
    # The guides use inline links. Also check Markdown reference definitions.
    links = re.findall(r"\]\(\s*<?([^\s)>]+)", text)
    links += re.findall(r"^\s*\[[^]]+\]:\s*<?([^\s>]+)", text, re.M)
    for link in links:
        url = urlsplit(link)
        if url.scheme or url.netloc:
            continue
        target = (path.parent / unquote(url.path)).resolve() if url.path else path
        require(target.is_relative_to(ROOT) and target.exists(), f"{path.name}: broken link {link}")
        if url.fragment and target.suffix == ".md":
            headings = re.findall(r"^#+\s+(.+)$", target.read_text(), re.M)
            ids = {re.sub(r"[^\w -]", "", h.lower()).replace(" ", "-") for h in headings}
            require(unquote(url.fragment) in ids, f"{path.name}: broken anchor {link}")


def inventory(text, prefix):
    line, = [line for line in text.splitlines() if line.startswith(prefix)]
    return re.findall(r"`([^`]+)`", line.partition("为")[2].partition("。")[0])


def error_codes(section):
    return sorted(code for cell in re.findall(r"^\| ([^|]+)\|", section, re.M)
                  for code in re.findall(r"`([^`]+)`", cell))


def check_discovery(docs, bins, work, env):
    manual = docs[MIGRATION]
    require(f"`{EXPECTED_PACKAGE_VERSION}`" in manual and f'serverInfo.version="{EXPECTED_PACKAGE_VERSION}"' in manual,
            "migration package version")
    require("`0.1.0`" not in manual, "stale 0.1.0 in migration guide")
    for binary in ("energon", "energon-mcp"):
        ver = subprocess.run([bins / binary, "--version"], cwd=work, env=env, text=True,
                             timeout=30, capture_output=True, check=True)
        require(ver.stdout.strip() == f"{binary} {EXPECTED_PACKAGE_VERSION}",
                f"{binary} version mismatch: {ver.stdout.strip()!r}")
    init_rpc = subprocess.run([bins / "energon-mcp"], cwd=work, env=env, text=True, timeout=30,
                              input='{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}\n',
                              capture_output=True, check=True)
    init_reply = json.loads(init_rpc.stdout)
    require(init_reply.get("result", {}).get("protocolVersion") == "2025-11-25"
            and init_reply.get("result", {}).get("serverInfo") == {
                "name": "energon-mcp", "version": EXPECTED_PACKAGE_VERSION},
            f"MCP initialize serverInfo mismatch: {init_reply!r}")
    tools = inventory(manual, "工具清单")
    static = inventory(manual, "静态主题")
    dynamic = inventory(manual, "动态主题")
    # Discovery accepts topic probes, but does not publish an exhaustive topic list.
    # Pin the complete list and the cache exceptions independently of the guide.
    expected = set("ops select gs metrics deform deform.ffd deform.rbf weight.field mesh.arap "
                   "mesh.clip_box mesh.fill_holes mesh.orient mesh.remesh mesh.repair "
                   "mesh.simplify mesh.split_nonmanifold render export errors".split())
    require(len(static) == len(expected) and set(static) == expected, "static topics")
    require(sorted(dynamic) == sorted("core history receipt mesh.health mesh.wall mesh.distance".split()),
            "dynamic topics")
    requests = []
    for topic in dynamic + static:
        args = {"topic": topic}
        if topic == "receipt":
            args["id"] = "missing"
        requests.append(json.dumps({"tool": "inspect", "args": args}))
    proc = subprocess.run([bins / "energon"], cwd=work, env=env, text=True, timeout=30,
                          input="\n".join(requests) + "\n", capture_output=True, check=True)
    rows = {}
    for topic, line in zip(dynamic + static, proc.stdout.splitlines(), strict=True):
        row = json.loads(line)
        require(row["ok"] is True, f"inspect {topic}")
        if topic == "receipt":
            require(row["receipt"] is None, "unexpected cached receipt")
        else:
            require(row["topic"] == topic, f"wrong topic {topic}")
        rows[topic] = row
    core = rows["core"]
    require(core["protocol"] == {"major": 1, "minor": 1} and core["registry"] == "1.4", "version")
    require(core["objects"] == [] and core["rev"] == 0, "dirty session")
    require([t["name"] for t in core["tools"]] == tools == ["inspect", "eval", "tx", "output"], "tools")
    rpc = subprocess.run([bins / "energon-mcp"], cwd=work, env=env, text=True, timeout=30,
                         input='{"jsonrpc":"2.0","id":1,"method":"tools/list"}\n',
                         capture_output=True, check=True)
    table = docs[PROTOCOL].split("### 完整 tools/list")[1].split("```json")[1].split("```")[0]
    require(json.loads(rpc.stdout) == {"jsonrpc": "2.0", "id": 1, "result": {"tools": core["tools"]}}
            and json.loads(table) == {"tools": core["tools"]}, "tools/list schema")
    advertised, other = manual.split("### inspect errors")[1].split("### 其他执行路径")
    codes = error_codes(advertised)
    require(codes == sorted(rows["errors"]["codes"]), "inspect errors inventory")
    # The GPU and U2 paths have codes outside the CPU discovery list.
    gpu = (ROOT / "crates/gpu/src/lib.rs").read_text()
    extra = set(re.findall(r'=> "(invalid_\w+|render_failed)"', gpu))
    extra.add("commit_gate_failed")
    require(error_codes(other) == sorted(extra), "additional execution codes")
    print(f"Discovery: {len(tools)} tools, {len(static)} static topics, {len(codes)} advertised codes")


def decode(row, index, mcp):
    if not mcp:
        return row
    require(row["jsonrpc"] == "2.0" and row["id"] == index and "error" not in row, "RPC envelope")
    result = row["result"]
    body = result["structuredContent"]
    block, = result["content"]
    require(block["type"] == "text", "MCP content type")
    if body["ok"] is False:
        require(result.get("isError") is True, "missing MCP error flag")
        # The guide's history_conflict has only the short error evidence fields.
        require(json.loads(block["text"]) == {"summary": True, **body}, "MCP error summary")
    else:
        require("isError" not in result, "MCP success flag must be omitted")
        expected = "ok:" + body["scene"] if "scene" in body else "ok"
        require(block["text"] == expected, "MCP success text")
    return body


def fields(row, **expected):
    for key, value in expected.items():
        require(type(row[key]) is type(value) and row[key] == value, f"wrong {key}: {row[key]!r}")


def check_flow(rows):
    (load, fix, before, failure, after, undo, dirty, redo, clean, export, lookup) = rows
    for i, row in enumerate(rows, 1):
        fields(row, ok=i != 4)
    fields(load, changed=0, scene="unchanged")
    for rev, row in enumerate((fix, undo, redo), 1):
        fields(row, scene="committed", rev=rev, tx=f"t{rev}", changed=1, revisions={"m1": rev + 1})
    repair, = fix["repairs"]
    fields(repair, step=2, duplicates=1, changed=1, degenerate=0, welds=0, rejected_welds=0,
           split_vertices=0)
    fields(before, topic="history", loaded=True, tx="t1", rev=1, undo=1, redo=0)
    fields(before["disk"], limit=2147483648)
    fields(failure, scene="aborted", code="history_conflict", changed=0, step=1, first_error_step=1)
    require(failure["recovery"] and before == after, "failed undo polluted history")
    for row in (undo, redo):
        fields(row, source="hot", cold_pages=0, verified_pages=0)
    fields(dirty, topic="mesh.health", src="m1@3", scene_rev=2, faces=2, duplicate_faces=1)
    fields(clean, topic="mesh.health", src="m1@4", scene_rev=3, faces=1, duplicate_faces=0,
           boundary_edges=3, area_m2=0.5, inconsistent_winding_edges=0)
    fields(clean["boundary_loops"], quality="measured", value=1)
    fields(clean["self_intersections"], quality="measured", value=0)
    fields(clean["volume_m3"], quality="undefined", reason="open")
    fields(clean["deviation_max"], quality="bounded", bounds=[0, 2])
    fields(export, scene="unchanged", changed=0, key="save", at={"m1": 4}, scene_rev=3,
           file="published", staged_readback="passed", readback="passed", path="clean.obj",
           verify="mesh-v1")
    require(lookup == export, "export lookup mismatch")


def check_route(work, route):
    mcp = route.startswith("mcp")
    directory = work / route
    requests = [json.loads(s) for s in (directory / "requests.jsonl").read_text().splitlines()]
    responses = (directory / "replies.jsonl").read_text().splitlines()
    require(len(requests) == len(responses) == 11, f"{route} request/reply count")
    tools = "eval eval inspect tx inspect tx inspect tx inspect output inspect".split()
    operations = [[{"op": "load", "args": ["dirty.obj", "mesh"]}],
                  [{"op": "on", "args": ["m1", 1]}, {"op": "mesh.repair", "args": []}]]
    if route.endswith("pipe"):
        operations = ['load("dirty.obj","mesh")', 'on("m1",1)|mesh.repair()']
    rows = []
    for i, (req, line, tool) in enumerate(zip(requests, responses, tools), 1):
        if mcp:
            fields(req, jsonrpc="2.0", method="tools/call", id=i)
            fields(req["params"], name=tool, session="demo")
            args = req["params"]["arguments"]
        else:
            fields(req, tool=tool, session="demo")
            args = req["args"]
        if tool == "eval":
            fields(args, p=operations[i - 1])
        elif tool == "tx":
            action, head = {4: ("undo", "t9"), 6: ("undo", "t1"), 8: ("redo", "t2")}[i]
            fields(args, action=action, head=head)
        elif tool == "output":
            fields(args, kind="export", scene_rev=3, at={"m1": 4},
                   q={"path": "clean.obj", "verify": "mesh-v1"})
        elif i == 11:
            fields(args, topic="receipt", id="save")
        elif i in (7, 9):
            fields(args, topic="mesh.health", id="m1")
        else:
            fields(args, topic="history")
        rows.append(decode(json.loads(line), i, mcp))
    check_flow(rows)
    # Independent OBJ oracle for this exact fixture, including order and face multiplicity.
    vertices = ["v 0 0 0", "v 1 0 0", "v 0 1 0"]
    for name, count in (("dirty.obj", 2), ("clean.obj", 1)):
        path = directory / name
        require(path.is_file() and not path.is_symlink() and
                path.read_text().splitlines() == vertices + ["f 1 2 3"] * count, f"{route} {name}")
    print(f"{route}: 11 receipts, history_conflict recovered, undo 2 faces, redo 1, OBJ verified")


def verify(bins):
    docs = {name: (ROOT / name).read_text(encoding="utf-8") for name in DOCUMENTS}
    for name, text in docs.items():
        check_document(ROOT / name, text)
    for binary in ("energon", "energon-mcp"):
        require((bins / binary).is_file() and os.access(bins / binary, os.X_OK), f"missing {bins / binary}")
    env = {k: v for k, v in os.environ.items() if not k.startswith("ENERGON_")}
    env["PATH"] = str(bins) + os.pathsep + os.defpath
    block, = re.findall(r"<!-- w2-example -->\n```sh\n(.*?)\n```", docs[GUIDE], re.S)
    example = re.fullmatch(r'''cd "\$\(mktemp -d\)"\npython3 - <<'PY'\n(.*?)\nPY\npwd''', block, re.S)
    require(example, "missing guide example")
    with tempfile.TemporaryDirectory(prefix="energon-w2-") as temp:
        root = Path(temp)
        env["TMPDIR"] = str(root)
        check_discovery(docs, bins, root, env)
        work = root / "example"
        work.mkdir(mode=0o700)
        # Execute the guide verbatim with the same Python as this verifier.
        proc = subprocess.run([sys.executable, "-I", "-B", "-"], cwd=work, env=env,
                              input=example[1], text=True, capture_output=True, timeout=135)
        require(proc.returncode == 0, f"guide failed: {proc.stderr.strip()}")
        for route in ROUTES:
            check_route(work, route)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    default = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target")) / "release"
    parser.add_argument("--bin-dir", type=Path, default=default, help="directory with energon and energon-mcp")
    args = parser.parse_args(argv)
    try:
        verify(args.bin_dir.resolve())
    except (OSError, ValueError, TypeError, IndexError, KeyError, subprocess.SubprocessError) as error:
        print(f"FAIL: {error}", file=sys.stderr)
        return 1
    print("PASS")
    return 0


if __name__ == "__main__":
    sys.exit(main())
