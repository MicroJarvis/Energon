# SPDX-License-Identifier: MIT
"""Reference transitions for the frozen A4 subset. No engine or example imports."""
from copy import deepcopy
from fractions import Fraction
import json
import math
import re

from baseline import decode, require, same


def failure(code, step, scene="aborted", **fields):
    return dict(scene=scene, changed=0, error=dict(code=code, step=step), **fields)


def publish(state, changes, **fields):
    state["base_rev"] += 1
    tx = "t" + str(state["base_rev"])
    state["history"].append(tx)
    rev = {}
    for obj in changes:
        state["rev"][obj] += 1
        rev[obj] = state["rev"][obj]
    return dict(scene="committed", tx=tx, rev=rev, changed=sum(changes.values()), **fields)


def parse_pair(request):
    # Only the fixture grammar. Parse JSON arguments without evaluating host code.
    ops = []
    for token in request["dsl"].split(" | ") if request["dsl"] else []:
        if match := re.fullmatch(r"([mg]\d+)@(\d+)", token):
            op, args = "on", [match[1], int(match[2])]
        else:
            op, raw = token.split("(", 1)
            args = decode("[" + raw.removesuffix(")") + "]")
        ops.append({"op": op, "args": args})
    same("PV1.dsl", ops, request["json"])
    return ops


def expressions(state, pre, request, a3, cameras):
    ops = parse_pair(request)
    vertices = deepcopy(pre["vertices"])
    evidence = dict(normalized=ops, writes=[], vertices=vertices)
    if not 1 <= len(ops) <= 64:
        return failure("bad_args", 65 if ops else 1), evidence
    arity = {"on": 2, "move_x": 1, "assert": 3}
    for i, item in enumerate(ops, 1):
        op, args = item["op"], item["args"]
        if arity.get(op) != len(args):
            return failure("bad_args", i), evidence
        if op == "move_x" and not re.fullmatch(r"\d+m", args[0]):
            return failure("bad_args", i), evidence
    for i, item in enumerate(ops, 1):
        op, args = item["op"], item["args"]
        if op == "on":
            obj, rev = args
            same("PV1.rev", state["rev"][obj], rev)
        elif op == "move_x":
            for vertex in vertices:
                vertex[0] += int(args[0][:-1])
            evidence["writes"].append(i)
        elif len(vertices) != args[2]:
            evidence["vertices"] = pre["vertices"]
            return failure("assert_failed", i, "rolled_back", verified=True), evidence
    return publish(state, {obj: len(vertices)}), evidence


def deletion(state, pre, request, a3, cameras):
    p = a3["A4"]["G01"]
    selection = pre["selection"]
    obj, rev = request["p"][0]["args"]
    same("PV2.asset", pre["asset"], p["boundary"]["case"])
    total = a3["cases"][pre["asset"]]["files"][0]["vertices"]
    same("PV2.session", selection["session"], state["session"])
    same("PV2.source", [selection["object"], selection["rev"]], [obj, rev])
    count = len(range(*selection["members"]))
    limit = Fraction(str(p["max_removed_fraction"]))
    same("PV2.threshold", request["p"][2]["args"][2], float(limit))
    same("PV2.use", request["p"][1]["args"], [selection["id"]])
    removed = []
    if pre["expired"]:
        result = failure("session_expired", 1)
    elif rev != state["rev"][obj]:
        result = failure(p["changed_since_preview"], 1)
    elif count * limit.denominator > total * limit.numerator:
        result = failure(p["over_limit"], 3)
    elif not count:
        result = failure(p["empty"], 4)
    else:
        removed = selection["members"]
        result = publish(state, {obj: count})
    receipts = [result]
    if retry := request.get("retry"):
        same("PV2.retry.key", retry["key"], request["key"])
        # Deduplication precedes a second revision check.
        if retry["p"] != request["p"]:
            result = failure("key_conflict", 1)
        receipts.append(result)
    retained = total - count if removed else total
    return result, dict(preview=selection, removed=removed, retained=retained, receipts=receipts)


def selection(state, pre, request, a3, cameras):
    sel = pre["selection"]
    same("PV3.session", sel["session"], state["session"])
    same("PV3.handle", request["p"][1]["args"], [sel["id"]])
    same("PV3.entry", request["p"][0]["args"], [sel["object"], state["rev"][sel["object"]]])
    evidence = dict(used=[], positions=deepcopy(pre["positions"]), rebound=None)
    if sel["space"] == "screen":
        if sel["view_rev"] != state["view_rev"]:
            return failure(a3["A4"]["X02"]["changed_camera"], 2), evidence
        if sel["occluder_rev"] != state["rev"]["g1"]:
            return failure("stale_rev", 2), evidence
    members = sel["members"]
    if sel["rev"] != state["rev"][sel["object"]]:
        if request["p"][1]["op"] != "rebind":
            return failure("stale_selection", 2), evidence
        mapping = pre["mapping"]
        if any(len(mapping[i]) != 1 for i in members):
            return failure("ambiguous_mapping", 2), evidence
        members = [mapping[i][0] for i in members]
        if len(set(members)) != len(members) or members != pre["oriented_face"]:
            return failure("ambiguous_mapping", 2), evidence
        evidence["rebound"] = dict(sel="s2", rev=state["rev"]["m1"], retained=len(members),
                                   lost=0, added=0, members=members)
    evidence["used"] = members
    for i in members:
        evidence["positions"][i][0] += request["p"][-1]["args"][1]
    return publish(state, {"m1": len(members)}), evidence


def concurrent_root(state, before, change):
    """Apply one independent PV4 write to the visible snapshot, never the private root."""
    if change is None:
        return before
    require(type(change) is dict and change.keys() == {"object", "member", "attribute", "value"},
            "PV4.concurrent: expected object, member, attribute and value")
    obj, member = change["object"], change["member"]
    column, value = change["attribute"], change["value"]
    if (obj, column) == ("g1", "opacity"):
        require(type(value) in (int, float) and 0 <= value <= 1, "PV4.concurrent.value: opacity")
        same("PV4.opacity length", len(before[column]), len(before["gs"]))
    elif (obj, column) == ("m1", "mesh"):
        require(type(value) is list and len(value) == 3 and
                all(type(x) in (int, float) and math.isfinite(x) for x in value),
                "PV4.concurrent.value: mesh position")
    else:
        raise ValueError("PV4.concurrent: invalid object or attribute")
    require(obj in state["rev"], "PV4.concurrent.object: missing revision")
    require(type(member) is int and 0 <= member < len(before[column]), "PV4.concurrent.member")
    if before[column][member] == value:
        return before
    live = deepcopy(before)
    live[column][member] = deepcopy(value)
    publish(state, {obj: 1})
    if live["selection"]["object"] == obj:
        live["selection_valid"] = False
    return live


def mixed(state, pre, request, a3, cameras):
    before = pre["root"]
    root = deepcopy(before)
    evidence = dict(staged=[], root=before)
    ops = request["p"]
    reads = []
    for i, item in enumerate(ops, 1):
        if item["op"] == "publish_file":
            return failure("non_atomic", i), evidence
        if item["op"] == "on":
            obj, rev = item["args"]
            require(type(rev) is int and rev > 0, "PV4.read.rev")
            if state["rev"].get(obj) != rev:
                return failure("stale_rev", i), evidence
            reads.append((i, obj, rev))
    if pre["budget"] < pre["reserve"]:
        return failure("resource_limit", 1), evidence
    active = None
    for i, item in enumerate(ops, 1):
        op, args = item["op"], item["args"]
        if op == "on":
            active = args[0]
            continue
        same("PV4.target", active, "m1" if op in ("rename", "move_x") else "g1")
        if op == "rename":
            root["name"] = args[0]
        elif op == "move_x":
            root["mesh"][0][0] += args[0]
        elif op == "use":
            same("PV4.selection", args[0], root["selection"]["id"])
            continue
        elif op == "delete":
            index = root["selection"]["members"][0]
            for col in ("gs", "opacity"):
                del root[col][index]
            root["selection_valid"] = False
        elif op == "assert":
            if len(root["gs"]) != args[2]:
                return failure("assert_failed", i, "rolled_back", verified=True), evidence
            continue
        else:
            raise ValueError(op)
        evidence["staged"].append(dict(step=i, root=deepcopy(root)))
        if pre["cancel_at"] == i:
            return failure("cancelled", i, "rolled_back", verified=True), evidence
    live = concurrent_root(state, before, pre["concurrent"])
    evidence["root"] = live
    for step, obj, pinned in reads:
        if state["rev"][obj] != pinned:
            if evidence["staged"]:
                return failure("stale_rev", step, "rolled_back", verified=True), evidence
            return failure("stale_rev", step), evidence

    # Merge only this batch's changed columns onto any unrelated external commit.
    delta = {key: value for key, value in root.items() if value != before[key]}
    changes = {}
    if delta.keys() & {"name", "mesh"}:
        changes["m1"] = 1
    if delta.keys() & {"gs", "opacity"}:
        changes["g1"] = 1
    if not changes:
        return dict(scene="unchanged", changed=0, why="read_only"), evidence
    evidence["root"] = {**live, **delta}
    return publish(state, changes), evidence


def history(state, pre, request, a3, cameras):
    content = pre["current"]
    events = []
    receipts = {}
    for call in request["calls"]:
        key = call["key"]
        if key in receipts:
            original, result = receipts[key]
            same("PV5.retry", call, original)
        elif call["head"] != state["history"][-1] or pre["owner"] != state["session"]:
            result = failure("history_conflict", 1)
        else:
            content = pre["prior"] if call["action"] == "undo" else pre["current"]
            result = publish(state, {"m1": 1})
        receipts[key] = call, result
        events.append(dict(receipt=result, vertices=content, state=deepcopy(state)))
    return result, dict(events=events)


def metrics(state, pre, request, a3, cameras):
    op = request["p"][1]
    if op["op"] == "tint":
        same("PV6.intersection", [x for x in pre["x"] if op["args"][0] <= x <= op["args"][1]], [])
        return dict(scene=a3["A4"]["G03"]["empty"], changed=0, why="no_overlap"), dict(
            members=[], colors=pre["colors"])
    metric = pre["metric"]
    name, cmp, limit = op["args"]
    same("PV6.metric", name, metric["method"])
    evidence = dict(measurement=metric)
    if metric["quality"] in ("unavailable", "unchecked"):
        return failure("unsupported", 2), evidence
    if metric["quality"] == "undefined":
        return failure("undefined_metric", 2), evidence
    if metric["quality"] == "sampled":
        return failure("indeterminate", 2), evidence
    same("PV6.comparator", cmp, "<=")
    low, high = metric["bounds"]
    if low > limit:
        return failure("assert_failed", 2), evidence
    if high > limit:
        return failure("indeterminate", 2), evidence
    return dict(scene="unchanged", changed=0, why="read_only"), evidence


def fold_pixels(pre, mode):
    # Two samples, one per triangle. Shaded uses the supplied vertex normals.
    pixels = []
    for a, b, c in pre["faces"]:
        origin = pre["xyz"][a]
        u, v = ([x-y for x, y in zip(pre["xyz"][i], origin)] for i in (b, c))
        n = [u[i-2]*v[i-1] - u[i-1]*v[i-2] for i in range(3)]
        if mode == "shaded":
            n = [sum(pre["normals"][i][j] for i in (a, b, c)) for j in range(3)]
        pixels.append([round(127.5 * (1 + x / math.hypot(*n))) for x in n])
    return pixels


def project(matrix, point):
    return [sum(x * col[i] for x, col in zip(point, matrix, strict=True)) for i in range(4)]


def rendering(state, pre, request, a3, cameras):
    q = request["q"]
    at = request["at"]
    same("PV7.at", at, {"m1": state["rev"]["m1"]})
    actual = {"device_lost": None, "mode_mismatch": "shaded"}.get(pre["fault"], q["mode"])
    evidence = dict(frames=[], backend=pre["backend"], at=at, actual_mode=actual)
    if actual != q["mode"]:
        return failure(a3["A4"]["X02"]["unavailable_gpu"], 1, "unchanged",
                       render="failed", at=at), dict(evidence, fault=pre["fault"])
    views = [v["id"] for v in cameras["views"]]
    same("PV7.views", q["views"], views)
    saved = [dict(id=v["id"], view_rev=v["view_rev"]) for v in cameras["views"]]
    same("PV7.replay", pre["replay"], dict(key="k2", kind="render", at=at, q=dict(q, views=saved)))
    tiles = []
    for view in cameras["views"]:
        pos = project(view["world_to_view"], pre["marker"] + [1])
        x, y, _, w = project(cameras["view_to_clip"], pos)
        marker = [round(v * q["tile"] / 2, 9) for v in (1+x/w, 1-y/w)]
        labels = a3["cases"]["X02-1"]["labels"]["views"][view["id"]]
        same("PV7.marker", marker, labels["marker_px"])
        tiles.append(dict(camera=view, marker_px=marker))
    frame = dict(mode=q["mode"], tiles=tiles, fold_rgb8=fold_pixels(pre, q["mode"]),
                 size=cameras["render"]["png"], projection=cameras["view_to_clip"])
    evidence["frames"] = [frame, frame]  # saved camera replay
    return dict(scene="unchanged", changed=0, render="ready", at=at), evidence


def persistence(state, pre, request, a3, cameras):
    # Tiny, fully embedded file contents. Staging and published re-open are distinct.
    same("PV8.at", request["at"], {"m1": state["rev"]["m1"]})
    src = bytes.fromhex(pre["source"])
    fault = pre["fault"]
    trace = dict(source=src.hex(), staged=None, published=None, reopened=None, edits=[])
    fields = dict(at=request["at"], file="failed", staged_readback="not_requested",
                  readback="not_requested")
    if fault == "disk_full":
        return failure("io_failed", 1, "unchanged", **fields), trace
    staged = src[:-1] if fault == "truncate" else src
    trace["staged"] = staged.hex()
    if staged != src:
        fields["staged_readback"] = "failed"
        return failure("roundtrip_mismatch", 1, "unchanged", **fields), trace
    fields.update(file="published", staged_readback="passed", readback="failed")
    # Simulate loss of red at vertex 0 after publishing (last 3x27+13 bytes).
    lost = src[:-70] + b"\x00" + src[-69:]
    published = lost if fault == "attribute_loss" else staged
    trace["published"] = published.hex()
    if fault == "reopen":
        return failure("io_failed", 1, "unchanged", **fields), trace
    trace["reopened"] = published.hex()
    if published != src:
        return failure("roundtrip_mismatch", 1, "unchanged", **fields), trace
    fields["readback"] = "passed"
    return dict(scene="unchanged", changed=0, **fields), trace


def compact(value):
    return json.dumps(value, separators=(",", ":"), ensure_ascii=True)


def cost(pre, request, tools, observed):
    # A4 byte tokenizer. Check original host wires before counting them.
    definitions = tools + request["extra_tools"]
    wire = compact({"tools": definitions}) + " " * request["wrapper_bytes"]
    same("PV9.injection", observed["injection"], wire)
    attempts = request["attempts"]
    same("PV9.attempts", observed["attempts"], attempts)
    calls = observed["attempts"]
    sizes = [len(x["reply"].encode()) for x in calls]
    injection = len(observed["injection"].encode())
    images = sum(len(x["images"]) for x in calls)
    total = injection + sum(sizes) + sum(len(x["prompt"].encode()) for x in calls)
    total += images * pre["image_tokens"]
    names = [tool["name"] for tool in decode(wire)["tools"]]
    result = dict(scene="unchanged", changed=0, why="within_budget")
    if names != ["inspect", "eval", "tx", "output"] or len(names) > 6:
        result = failure("tool_count", 1, "unchanged")
    elif injection > 1500:
        result = failure("schema_budget", 1, "unchanged")
    else:
        for i, (call, size) in enumerate(zip(calls, sizes), 1):
            if decode(call["reply"])["ok"] and size > 80:
                result = failure("receipt_budget", i, "unchanged")
                break
            if call["images"]:
                result = failure("unexpected_image", i, "unchanged")
                break
    counts = dict(tools=len(names), definition=injection, receipts=sizes,
                  calls=len(calls), images=images, total=total)
    return result, dict(injection=wire, attempts=attempts, counts=counts)


RULES = {"PV1": expressions, "PV2": deletion, "PV3": selection, "PV4": mixed,
         "PV5": history, "PV6": metrics, "PV7": rendering, "PV8": persistence}
