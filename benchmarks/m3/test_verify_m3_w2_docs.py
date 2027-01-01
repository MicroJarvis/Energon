"""Black-box controls for the W2 verifier. No installed Energon required."""

import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest

HERE = Path(__file__).resolve().parent
VERIFY = HERE / "verify_m3_w2_docs.py"


def receipts(fault):
    """Minimal deterministic peer. Each negative differs from the control by one fault."""
    def commit(n):
        return dict(ok=True, scene="committed", rev=n, tx=f"t{n}", changed=1, revisions={"m1": n+1})

    history = dict(ok=True, topic="history", loaded=True, tx="t1", rev=1, undo=1, redo=0,
                   disk={"limit": 2147483648})
    repair = dict(step=2, duplicates=1, changed=1, degenerate=0, welds=0, rejected_welds=0,
                  split_vertices=0)
    conflict = dict(ok=False, scene="aborted", code="history_conflict", changed=0, step=1,
                    first_error_step=1, recovery="refresh head")
    hot = dict(source="hot", cold_pages=0, verified_pages=0)
    dirty = dict(ok=True, topic="mesh.health", src="m1@3", scene_rev=2, faces=2, duplicate_faces=1)
    clean = dict(ok=True, topic="mesh.health", src="m1@4", scene_rev=3, faces=1, duplicate_faces=0,
                 boundary_edges=3, area_m2=0.5, inconsistent_winding_edges=0,
                 boundary_loops=dict(quality="measured", value=1),
                 self_intersections=dict(quality="measured", value=0),
                 volume_m3=dict(quality="undefined", reason="open"),
                 deviation_max=dict(quality="bounded", bounds=[0, 2]))
    output = dict(ok=True, scene="unchanged", changed=0, key="save", at={"m1": 4}, scene_rev=3,
                  file="published", staged_readback="passed", readback="passed", path="clean.obj",
                  verify="mesh-v1")
    if fault == "bad-stage":
        output["staged_readback"] = "failed"
    return [dict(ok=True, scene="unchanged", changed=0), dict(commit(1), repairs=[repair]),
            history, conflict, dict(history, rev=2) if fault == "pollute" else history,
            conflict if fault == "no-recovery" else dict(commit(2), **hot), dirty,
            dict(commit(3), **hot), clean, output, output]


def peer():
    fault = os.environ["W2_FAULT"]
    if any(key.startswith("ENERGON_") for key in os.environ):
        raise SystemExit("leaked environment")
    if sys.argv[1:] == ["--version"]:
        version = "0.1.0" if fault == "cli-version" else "1.0.1"
        print(f"{Path(__file__).name} {version}")
        return
    table, codes = json.loads((HERE / "fixture.json").read_text())
    calls = [json.loads(line) for line in sys.stdin]
    if calls[0].get("method") == "initialize":
        version = "0.1.0" if fault == "mcp-version" else "1.0.1"
        print(json.dumps(dict(jsonrpc="2.0", id=1, result=dict(
            protocolVersion="2025-11-25", capabilities=dict(tools={}),
            serverInfo=dict(name="energon-mcp", version=version)))))
        return
    if calls[0].get("method") == "tools/list":
        print(json.dumps(dict(jsonrpc="2.0", id=1, result=table)))
        return
    if calls[0].get("tool") == "inspect":
        for call in calls:
            topic = call["args"]["topic"]
            body = dict(ok=True, topic=topic, receipt=None)
            if topic == "core":
                body.update(table, objects=[], rev=0, protocol=dict(major=1, minor=1), registry="1.4")
                if fault == "tools":
                    body["tools"][1]["name"] = "other"
            if topic == "errors":
                body["codes"] = codes[:-1] if fault == "codes" else codes
            if topic == "mesh.repair" and fault == "topic":
                body["ok"] = False
            print(json.dumps(body))
        return
    lines = Path("dirty.obj").read_text().splitlines(keepends=True)
    Path("clean.obj").write_text("".join(lines if fault == "tamper" else lines[:-1]))
    for i, body in enumerate(receipts(fault), 1):
        if calls[0].get("method") == "tools/call":
            result = dict(structuredContent=body)
            text = "ok:" + body["scene"] if "scene" in body else "ok"
            if not body["ok"]:
                if fault != "missing-flag":
                    result["isError"] = True
                text = json.dumps(dict(body, summary=fault != "summary"))
            elif fault == "legacy":
                result["isError"] = False
            result["content"] = [dict(type="text", text=text)]
            body = dict(jsonrpc="2.0", id=i, result=result)
        print(json.dumps(body))


class DocsGateTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.bins = self.root / "release"
        self.bins.mkdir()
        for name in ("energon", "energon-mcp"):
            path = self.bins / name
            path.write_text(f"#!{sys.executable}\n" + Path(__file__).read_text())
            path.chmod(0o700)
        docs = HERE.parents[1] / "docs"
        table = (docs / "03-agent-protocol-v1.md").read_text().split("### 完整 tools/list")[1]
        table = json.loads(table.split("```json")[1].split("```")[0])
        manual = (docs / "09-migration.md").read_text().split("### inspect errors")[1].split("### 其他")[0]
        codes = re.findall(r"`([^`]+)`", " ".join(re.findall(r"^\| ([^|]+)\|", manual, re.M)))
        (self.bins / "fixture.json").write_text(json.dumps((table, codes)))

    def run_gate(self, fault="none", extra=""):
        env = dict(os.environ, ENERGON_H1_SESSION_TTL_MS="0", W2_FAULT=fault,
                   TMPDIR=str(self.root), CARGO_TARGET_DIR=str(self.root))
        command = [sys.executable, "-B", str(VERIFY)]
        if extra:
            # Inject a documentation fault in memory without editing the checkout.
            program = f"""
import sys
sys.path.insert(0, {str(HERE)!r})
import verify_m3_w2_docs as gate
original = gate.Path.read_text
def read(path, *args, **kwargs):
    return original(path, *args, **kwargs) + ({extra!r} if path == gate.ROOT / gate.GUIDE else '')
gate.Path.read_text = read
sys.exit(gate.main())
"""
            command = [sys.executable, "-B", "-c", program]
        return subprocess.run(command, cwd=self.root, env=env, text=True, capture_output=True, timeout=30)

    def reject(self, reason, **kwargs):
        result = self.run_gate(**kwargs)
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn("PASS", result.stdout + result.stderr)
        self.assertIn(reason, result.stderr)

    def test_control_and_environment(self):
        result = self.run_gate()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(result.stdout.endswith("PASS\n"))

    def test_broken_link(self):
        self.reject("broken link", extra="[missing](missing-w2.md)")

    def test_local_paths(self):
        for prefix in ("/" + "Users/", "/private/" + "tmp/"):
            self.reject("local path", extra=prefix + "example")

    def test_discovery(self):
        for fault, reason in [("tools", "tools"), ("codes", "inventory"), ("topic", "mesh.repair"),
                              ("cli-version", "version mismatch"),
                              ("mcp-version", "serverInfo mismatch")]:
            with self.subTest(fault=fault):
                self.reject(reason, fault=fault)

    def test_mcp(self):
        for fault in ("legacy", "missing-flag", "summary"):
            with self.subTest(fault=fault):
                self.reject("MCP", fault=fault)

    def test_unrecovered_or_polluted_history(self):
        for fault in ("pollute", "no-recovery"):
            with self.subTest(fault=fault):
                self.reject("unexpected receipt", fault=fault)

    def test_bad_receipt(self):
        self.reject("staged_readback", fault="bad-stage")

    def test_tampered_file(self):
        self.reject("clean.obj", fault="tamper")


if __name__ == "__main__":
    if Path(__file__).name in ("energon", "energon-mcp"):
        peer()
    else:
        unittest.main()
