"""CLI and MCP shutdown with a private spill directory (non-root Unix)."""
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile
import time


def run(binary, mode):
    mcp = binary.name.endswith("-mcp")
    with tempfile.TemporaryDirectory(prefix="spill-eof-") as tmp:
        directory = Path(tmp)
        (directory / "in.obj").write_text("v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n")
        cold = directory / "cold"
        cold.mkdir()
        with subprocess.Popen([binary], cwd=directory, env=dict(os.environ, TMPDIR=str(cold)),
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE, text=True) as proc:
            counter = 0

            def call(tool, **args):
                nonlocal counter
                counter += 1
                if mcp:
                    msg = dict(jsonrpc="2.0", id=counter, method="tools/call",
                               params=dict(session=session, name=tool, arguments=args))
                else:
                    msg = dict(session=session, tool=tool, args=args)
                print(json.dumps(msg), file=proc.stdin, flush=True)
                reply = json.loads(proc.stdout.readline())
                if mcp:
                    assert reply["id"] == counter
                    reply = reply["result"]["structuredContent"]
                assert reply["ok"], reply
                return reply

            def settled():
                deadline = time.monotonic() + 60
                while time.monotonic() < deadline:
                    state = call("inspect", topic="history")
                    if not state["pending_pages"]:
                        assert state["disk"]["reserved"] == 0
                        return state
                raise TimeoutError("waiting for spill")

            multi = mode == "broken_multi"
            paths = set()
            for session in (["s", "other"] if multi else ["s"]):
                call("eval", key="load", p='load("in.obj","mesh")')
                for rev in range(1, 9217):
                    call("eval", key=f"e{rev}", p=f"m1@{rev}|move_x(1)")
                state = settled()
                assert state["disk"]["live"] == 16384 and state["error"] is None
                added = set(cold.glob("*.cold")) - paths
                assert len(added) == 1
                paths.update(added)
                if session == "s":
                    blocked, = added
            immutable = multi and hasattr(os, "chflags")
            try:
                if multi:
                    # Only the first session loses unlink access. Both
                    # sessions share TMPDIR and must reach shutdown.
                    if immutable:
                        os.chflags(blocked, stat.UF_IMMUTABLE)
                    else:
                        blocked.rename(directory / "saved")
                        blocked.mkdir()
                    proc.stderr.close()
                elif mode != "normal":
                    cold.chmod(0o500)
                if mode == "repaired":
                    call("eval", key="trigger", p="m1@9217|move_x(1)")
                    failure = settled()
                    assert failure["error"] == "cold_io", failure
                    cold.chmod(0o700)
                    call("eval", key="retry", p="m1@9218|move_x(1)")
                    state = settled()
                    assert state["error"] is None and state["disk"]["live"] == 49152
                proc.stdin.close()
                code = proc.wait(timeout=60)
                tail = proc.stdout.read()
                diagnostic = None if multi else proc.stderr.read()
                if multi:
                    assert set(cold.iterdir()) == {blocked}
                remaining = [(p.suffix, p.stat().st_size) for p in cold.iterdir()]
            finally:
                if immutable:
                    os.chflags(blocked, 0)
                cold.chmod(0o700)
            assert not tail, tail
            if multi:
                assert code == 1, code
                if immutable:
                    assert remaining == [(".cold", 16384)], remaining
            elif mode == "blocked":
                assert code == 1 and "cold_io" in diagnostic, (code, diagnostic)
                assert remaining == [(".cold", 16384)], remaining
            else:
                assert code == 0 and not diagnostic and not remaining, (code, diagnostic, remaining)
            print(json.dumps(dict(binary=binary.name, mode=mode, before=state, exit=code,
                                  stderr=diagnostic, stdout_tail=tail, sessions=len(paths),
                                  cleared=len(paths - set(cold.iterdir())), remaining=remaining)),
                  flush=True)


if __name__ == "__main__":
    if not __debug__ or len(sys.argv) != 2:
        sys.exit("python3 -B tools/test_cold_eof.py BIN_DIR")
    for name in ["energon", "energon-mcp"]:
        for case in ["normal", "repaired", "blocked", "broken_multi"]:
            run(Path(sys.argv[1]).resolve() / name, case)
