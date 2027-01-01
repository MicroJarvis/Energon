"""Drive the production 144 MiB spill threshold via all four wire routes."""
import argparse
import gzip
import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess
import tempfile
import time


PAGE = 16384
LIMIT = 2**31
# Frozen protocol, capability list, registry, session and tool schemas.
CORE_SHA = "b5844874d6c400b312bdd9c57e8cf81c67400528fd1aff53354dfecab116d086"


# Translate all three control rows in the same cage through all 9216 commits.
FFD = ("deform.ffd", "whole", "world",
       [[4, 4, 4], [-1, -1, -1], [9217, 2, 1], [[1, 0, 0]] * 64],
       "euclidean", 1, [0, 1, 2], [])


def canonical(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"), allow_nan=False)


def mcp_content_summary(receipt):
    if receipt.get("ok") is False:
        keys = (
            "ok", "topic", "scene", "code", "first_error_step", "step", "changed",
            "file", "staged_readback", "readback", "reason", "detail", "recovery",
        )
    else:
        keys = ("ok", "topic", "scene", "render")
    return {"summary": True, **{key: receipt[key] for key in keys if key in receipt}}


def same(actual, expected, field):
    # True, 1 and 1.0 must be distinct on the wire.
    if canonical(actual) != canonical(expected):
        raise ValueError(field)


def unique(pairs):
    obj = dict(pairs)
    if len(obj) != len(pairs):
        raise ValueError("duplicate history field")
    return obj


def snapshot(rev, undo, redo=0, *, hot_undo=0, hot_redo=0, failed=0,
             restores=0, writes=1, peak=1, pending=0):
    return dict(ok=True, topic="history", loaded=True, rev=rev, tx=f"t{rev}",
                undo=undo, redo=redo, hot_undo=hot_undo, hot_redo=hot_redo,
                cold_undo=restores, cold_redo=0, failed=failed, cold_failed=failed,
                pending_pages=pending, writes=writes, restores=restores, error=None,
                recovery=None, cleanup_error=None, disk=dict(limit=LIMIT, reserved=pending*PAGE,
                live=(writes-restores)*PAGE, peak=peak*PAGE))


def commit(rev, source=None):
    data = dict(ok=True, scene="committed", tx=f"t{rev}", rev=rev,
                changed=1 if source else 3, revisions=dict(m1=rev+1))
    if source:
        pages = int(source == "cold")
        data.update(source=source, cold_pages=pages, verified_pages=pages)
    return data


def refusal(key):
    missing = key == "missing"
    recovery = ("restore the missing block or free disk space and check access" if missing
                else "restore the verified cold block from a trusted copy")
    code = "cold_io" if missing else "cold_corrupt"
    reason = ("the required cold page could not be read" if missing
              else "the required cold page failed integrity validation")
    return dict(ok=False, scene="aborted", code=code, first_error_step=1, step=1,
                changed=0, reason=reason, source="cold", cold_pages=1,
                verified_pages=0, recovery=recovery+" before retrying with a new key")


class History:
    """Replay the fixture independently of the driver, including polls and cached reads."""

    def __init__(self, name, target=None, ffd=False):
        self.ffd = ffd
        self.name = name
        self.target = target
        self.calls = 0
        self.transcript = hashlib.sha256()
        self.plan = self.steps()
        self.expected = next(self.plan)

    def steps(self):
        pipe = self.name.endswith("-pipe")

        def move(key, rev):
            ops = (f'on("m1",{rev})|move_x(1)' if pipe else
                   [dict(op="on", args=["m1", rev]), dict(op="move_x", args=[1])])
            if self.ffd:
                name, *args = FFD
                ops = (f'on("m1",{rev})|{name}(' + ",".join(map(json.dumps, args)) + ")"
                       if pipe else [dict(op="on", args=["m1", rev]), dict(op=name, args=args)])
            return "eval", dict(key=key, p=ops), commit(rev)

        def tx(key, rev, reply, action="undo"):
            return "tx", dict(key=key, head=f"t{rev}", action=action), reply

        def poll(done, may_write=False):
            choices = [done]
            if may_write:
                pending = dict(done, writes=done["writes"]-1, pending_pages=1,
                               disk=dict(done["disk"], reserved=PAGE, live=0))
                choices.append(pending)
            while True:
                row = yield "inspect", dict(topic="history"), choices
                if row["pending_pages"] == 0:
                    break

        load = 'load("in.obj","mesh")' if pipe else [dict(op="load", args=["in.obj", "mesh"])]
        yield "eval", dict(key="load", p=load), dict(ok=True, scene="unchanged", changed=0)
        yield move("first", 1)
        for rev, action in enumerate(("undo", "redo"), 1):
            event = tx(action, rev, commit(rev+1, "hot"), action)
            yield event
            yield event
        yield from poll(snapshot(3, 1, hot_undo=1, hot_redo=1, writes=0, peak=0))
        for i in range(2, 9217):
            yield move(f"e{i}", i+2)
        yield from poll(snapshot(9218, 9216, hot_undo=1, hot_redo=1), True)
        # The driver reads the chosen page after the last settled poll.
        yield None
        target = self.target
        if type(target) is not int or not 0 <= target < 9216:
            raise ValueError("cold target")
        rev = 9218
        for i in range(9215, target, -1):
            yield tx(f"u{i}", rev, commit(rev+1, "hot"))
            rev += 1
        depth = 9215-target
        before = snapshot(rev, target+1, depth, hot_undo=depth+1, hot_redo=1)
        yield from poll(before)
        core = ("inspect", {}, dict(rev=rev, tx=f"t{rev}",
                                    objects=[dict(id="m1", kind="mesh", rev=rev+1, count=3)]))
        yield core
        for n, key in enumerate(("bit", "short", "missing", "retry"), 1):
            reply = commit(rev+1, "cold") if key == "retry" else refusal(key)
            event = tx(key, rev, reply)
            yield event
            yield event
            yield "inspect", dict(topic="receipt", id=key), reply
            if n <= 3:
                yield from poll(dict(before, failed=n, cold_failed=n))
                yield core
        final = snapshot(rev+1, target, depth+1, hot_undo=depth+1, hot_redo=1,
                         failed=3, restores=1, writes=2, peak=2)
        yield from poll(final, True)
        yield tx("forward", rev+1, commit(rev+2, "hot"), "redo")
        end = dict(final, rev=rev+2, tx=f"t{rev+2}", undo=target+1, redo=depth, hot_redo=2)
        yield from poll(end)
        yield dict(route=self.name, target=target, before=before, restored=reply,
                   final=final, end=end, files_after_exit=[])

    def validate(self, wire, reply):
        if self.expected is None:
            self.expected = next(self.plan)
        if not isinstance(self.expected, tuple):
            raise ValueError("extra history event")
        tool, args, expected = self.expected
        if "-mcp-" in self.name:
            i = self.calls+1
            request = dict(jsonrpc="2.0", id=i, method="tools/call",
                           params=dict(session="s", name=tool, arguments=args))
            result = reply["result"]
            row = result["structuredContent"]
            text = result["content"][0]["text"]
            if row["ok"] is False:
                summary = json.loads(text, object_pairs_hook=unique)
                same(summary != row, True, "history MCP compact text")
                same(summary, mcp_content_summary(row), "history MCP summary")
                expected_result = dict(isError=True,
                                       content=[dict(type="text", text=text)],
                                       structuredContent=row)
            else:
                expected_text = (f"ok:{row['scene']}"
                                 if "scene" in row else "ok")
                same(text, expected_text, "history MCP success text")
                expected_result = dict(content=[dict(type="text", text=text)],
                                       structuredContent=row)
            same(reply, dict(jsonrpc="2.0", id=i, result=expected_result), "history MCP")
        else:
            request = dict(session="s", tool=tool, args=args)
            row = reply
        same(wire, request, "history request order")
        if isinstance(expected, list):
            if canonical(row) not in map(canonical, expected):
                raise ValueError("history counters")
        elif tool == "inspect" and not args:
            fixed = {k: v for k, v in row.items() if k not in expected}
            same({k: row[k] for k in expected}, expected, "history head")
            if hashlib.sha256(canonical(fixed).encode()).hexdigest() != CORE_SHA:
                raise ValueError("history core")
        else:
            if "source" in expected:
                fields = ("source", "cold_pages", "verified_pages")
                same([row.get(k) for k in fields], [expected[k] for k in fields],
                     expected["source"]+" tx pages")
            same(row, expected, "history receipt")
        return row

    def accept(self, wire, reply):
        row = self.validate(wire, reply)
        self.calls += 1
        self.transcript.update((canonical([wire, reply])+"\n").encode())
        self.expected = self.plan.send(row)
        return row

    def finish(self, summary):
        if not isinstance(self.expected, dict):
            raise ValueError("incomplete history")
        same(summary, dict(self.expected, calls=self.calls, transcript=self.transcript.hexdigest()),
             "history summary")


def route(binary, pipe, output, ffd=False):
    mcp = binary.name.endswith("-mcp")
    name = binary.name + ("-pipe" if pipe else "-json")
    with tempfile.TemporaryDirectory(prefix=name + "-") as tmp, \
            gzip.open(output / (name + ".jsonl.gz"), "xt") as evidence:
        directory = Path(tmp)
        cold = directory / "cold"
        cold.mkdir()
        (directory / "in.obj").write_text("v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n")
        counter = 0
        history = History(name, ffd=ffd)
        move = FFD if ffd else ("move_x", 1)

        def call(tool, **args):
            nonlocal counter
            counter += 1
            if mcp:
                wire = dict(jsonrpc="2.0", id=counter, method="tools/call",
                            params=dict(session="s", name=tool, arguments=args))
            else:
                wire = dict(session="s", tool=tool, args=args)
            print(json.dumps(wire), file=proc.stdin, flush=True)
            reply = json.loads(proc.stdout.readline(), object_pairs_hook=unique)
            row = history.accept(wire, reply)
            print(json.dumps([wire, reply], separators=(",", ":")), file=evidence)
            return row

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
            assert edit("first", ("on", "m1", 1), move)["tx"] == "t1"
            for rev, action in [(1, "undo"), (2, "redo")]:
                hot = tx(action, rev, action)
                assert hot["ok"] and hot["source"] == "hot" and hot["cold_pages"] == 0
                assert hot == tx(action, rev, action)
            start = settled()
            assert start["hot_undo"] == start["hot_redo"] == 1
            # Each move replaces exactly one 16 KiB X page. Its first float
            # identifies which historical state the asynchronous worker chose.
            for i in range(2, 9217):
                receipt = edit(f"e{i}", ("on", "m1", i + 2), move)
                assert receipt["ok"] and receipt["rev"] == i + 2, receipt
            state = settled()
            assert state["writes"] == 1 and state["disk"]["live"] == 16384, state
            path, = cold.iterdir()
            assert path.suffix == ".cold"
            original = path.read_bytes()
            target = int(struct.unpack_from("=f", original)[0])
            assert 0 <= target < 9216 and len(original) == 16384
            history.target = target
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
        summary = dict(route=name, calls=counter, target=target, before=before,
                       restored=restored, final=final, end=end, files_after_exit=[],
                       transcript=history.transcript.hexdigest())
        history.finish(summary)
        print(json.dumps(summary), flush=True)


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Assertions required")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bin_dir", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--ffd", action="store_true", help="use deform.ffd for every position edit")
    args = parser.parse_args()
    args.output.mkdir()
    for binary in ("energon", "energon-mcp"):
        for is_pipe in (False, True):
            route(args.bin_dir.resolve() / binary, is_pipe, args.output, args.ffd)
