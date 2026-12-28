"""Drive the production 144 MiB spill threshold via all four wire routes."""
import argparse
import gzip
import json
import os
from pathlib import Path
import struct
import subprocess
import tempfile
import time


def route(binary, pipe, output):
    mcp = binary.name.endswith("-mcp")
    name = binary.name + ("-pipe" if pipe else "-json")
    with tempfile.TemporaryDirectory(prefix=name + "-") as tmp, \
            gzip.open(output / (name + ".jsonl.gz"), "xt") as evidence:
        directory = Path(tmp)
        cold = directory / "cold"
        cold.mkdir()
        (directory / "in.obj").write_text("v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n")
        counter = 0

        def call(tool, **args):
            nonlocal counter
            counter += 1
            if mcp:
                wire = dict(jsonrpc="2.0", id=counter, method="tools/call",
                            params=dict(session="s", name=tool, arguments=args))
            else:
                wire = dict(session="s", tool=tool, args=args)
            print(json.dumps(wire), file=proc.stdin, flush=True)
            reply = json.loads(proc.stdout.readline())
            print(json.dumps([wire, reply], separators=(",", ":")), file=evidence)
            if mcp:
                assert reply["id"] == counter
                result = reply["result"]
                reply = result["structuredContent"]
                assert json.loads(result["content"][0]["text"]) == reply
                assert result["isError"] == (not reply["ok"])
            return reply

        def edit(key, *ops):
            if pipe:
                p = "|".join(op + "(" + ",".join(map(json.dumps, args)) + ")"
                             for op, *args in ops)
            else:
                p = [dict(op=op, args=args) for op, *args in ops]
            return call("eval", key=key, p=p)

        def settled():
            deadline = time.monotonic() + 60
            while time.monotonic() < deadline:
                data = call("inspect", topic="history")
                assert data["ok"] and data["error"] is None, data
                if data["pending_pages"] == 0:
                    assert data["disk"]["reserved"] == 0
                    assert data["disk"]["limit"] == 2147483648
                    return data
            raise TimeoutError("spill queue")

        def tx(key, rev, action="undo"):
            return call("tx", key=key, head=f"t{rev}", action=action)

        with subprocess.Popen([binary], cwd=directory, env=dict(os.environ, TMPDIR=str(cold)),
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as proc:
            assert edit("load", ("load", "in.obj", "mesh"))["ok"]
            assert edit("first", ("on", "m1", 1), ("move_x", 1))["tx"] == "t1"
            for rev, action in [(1, "undo"), (2, "redo")]:
                hot = tx(action, rev, action)
                assert hot["ok"] and hot["source"] == "hot" and hot["cold_pages"] == 0
                assert hot == tx(action, rev, action)
            start = settled()
            assert start["hot_undo"] == start["hot_redo"] == 1
            # Each move replaces exactly one 16 KiB X page. Its first float
            # identifies which historical state the asynchronous worker chose.
            for i in range(2, 9217):
                receipt = edit(f"e{i}", ("on", "m1", i + 2), ("move_x", 1))
                assert receipt["ok"] and receipt["rev"] == i + 2, receipt
            state = settled()
            assert state["writes"] == 1 and state["disk"]["live"] == 16384, state
            path, = cold.iterdir()
            assert path.suffix == ".cold"
            original = path.read_bytes()
            target = int(struct.unpack_from("=f", original)[0])
            assert 0 <= target < 9216 and len(original) == 16384
            rev = 9218
            for i in range(9215, target, -1):
                r = tx(f"u{i}", rev)
                assert r["ok"] and r["source"] == "hot", r
                rev += 1
            before = settled()
            assert before["undo"] == target + 1 and before["redo"] == 9215 - target
            assert before["hot_undo"] == 9216 - target
            core = call("inspect")
            assert core["tx"] == f"t{rev}" and core["rev"] == rev
            for n, fault in enumerate(["bit", "short", "missing"], 1):
                if fault == "missing":
                    path.unlink()
                elif fault == "short":
                    path.write_bytes(original[:-1])
                else:
                    path.write_bytes(original[:-1] + bytes([original[-1] ^ 1]))
                r = tx(fault, rev)
                assert not r["ok"] and r["changed"] == 0 and r["scene"] == "aborted", r
                assert r["code"] == ("cold_io" if fault == "missing" else "cold_corrupt")
                assert r["source"] == "cold" and r["cold_pages"] == 1 and r["verified_pages"] == 0
                assert r["recovery"] and r == tx(fault, rev) == call("inspect", topic="receipt", id=fault)
                after = settled()
                assert after == dict(before, failed=n, cold_failed=n), after
                assert call("inspect") == core
                path.write_bytes(original)
            restored = tx("retry", rev)
            assert restored["ok"] and restored["source"] == "cold"
            assert restored["verified_pages"] == restored["cold_pages"] == 1
            assert restored == tx("retry", rev) == call("inspect", topic="receipt", id="retry")
            final = settled()
            assert final["undo"] == target and final["redo"] == 9216 - target
            assert final["cold_undo"] == final["restores"] == 1 and final["failed"] == 3
            assert final["rev"] == rev + 1 and final["tx"] == f"t{rev + 1}"
            assert tx("forward", rev + 1, "redo")["ok"]
            end = settled()
            assert end["undo"] == before["undo"] and end["redo"] == before["redo"]
            proc.stdin.close()
            assert proc.wait(timeout=60) == 0
        assert not list(cold.iterdir())
        print(json.dumps(dict(route=name, calls=counter, target=target, before=before,
                              restored=restored, final=final, end=end, files_after_exit=[])),
              flush=True)


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Assertions required")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bin_dir", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    args.output.mkdir()
    for binary in ("energon", "energon-mcp"):
        for is_pipe in (False, True):
            route(args.bin_dir.resolve() / binary, is_pipe, args.output)
