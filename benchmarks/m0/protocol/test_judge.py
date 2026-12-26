# SPDX-License-Identifier: MIT
"""Mutation tests for A4. Run from this directory with python3 -B -m unittest -v."""
from copy import deepcopy
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

import baseline
from baseline import HERE, decode
import judge
import rules


def record(bundle, name):
    return next(x for x in bundle["records"] if x["id"] == name)


def alter(data, path, value):
    *parents, leaf = path.split(".")
    for k in parents:
        data = data[int(k)] if isinstance(data, list) else data[k]
    data[int(leaf) if isinstance(data, list) else leaf] = value


def leaves(data, prefix=""):
    if isinstance(data, dict):
        for k, v in data.items():
            yield from leaves(v, prefix + "." + k if prefix else k)
    elif isinstance(data, list):
        for i, v in enumerate(data):
            yield from leaves(v, f"{prefix}.{i}")
    else:
        yield prefix, data


class Contract(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.plan = judge.frozen(HERE / "plan.json")
        cls.bundle = decode((HERE / "example.json").read_bytes())
        cls.a3, cls.cameras = baseline.check()

    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.tmp = Path(directory.name)

    def cli(self, bundle, *args, error=None):
        path = self.tmp / "run.json"
        path.write_text(bundle if isinstance(bundle, str) else json.dumps(bundle))
        command = [sys.executable, "-B", HERE / "judge.py", path, *args]
        proc = subprocess.run(command, text=True, capture_output=True)
        self.assertEqual(proc.returncode, int(error is not None), proc.stderr or proc.stdout)
        report = decode(proc.stdout)
        self.assertEqual(report["scope"], "contract")
        self.assertEqual(report["verdict"], "fail" if error else "pass")
        if error:
            self.assertIn(error, report["diagnostic"])
        return report

    def test_expected_refusals_are_successful_observations(self):
        run = deepcopy(self.bundle)
        run["records"].reverse()
        report = self.cli(run)
        self.assertEqual(len(report["cases"]), 57)
        self.assertEqual(sum(c["kind"] == "negative" for c in report["cases"]), 43)
        self.assertEqual(list(report["groups"]), judge.GROUPS)
        self.assertEqual(report["inputs_checked"], 12)
        self.assertEqual(report["a3"], baseline.PINS)

    def test_schema_and_plan_agree(self):
        defs = decode((HERE / "contract.schema.json").read_bytes())["$defs"]
        self.assertEqual(defs["id"]["enum"], [c["id"] for c in self.plan["cases"]])
        run = defs["run"]["properties"]
        self.assertEqual(run["plan_sha256"]["const"], judge.PLAN_SHA256)
        self.assertEqual(run["records"]["minItems"], len(self.bundle["records"]))
        for key, digest in baseline.PINS.items():
            self.assertEqual(defs["a3"]["properties"][key]["const"], digest)
        for case in self.plan["cases"]:
            group = case["id"].split(".")[0].lower()
            fields = defs[group].get("oneOf", [defs[group]])
            self.assertTrue(any(set(f["required"]) <= set(case["required"])
                                <= set(f["properties"]) for f in fields), case["id"])

    def test_every_group_cli(self):
        for group in judge.GROUPS:
            cases = [x for x in self.plan["cases"] if x["id"].startswith(group + ".")]
            pos = next(c["id"] for c in cases if c["kind"] == "positive")
            neg = next(c["id"] for c in cases if c["kind"] == "negative")
            for defect in ["missing negative", "duplicate", "wrong code", "missing evidence",
                           "contradiction", "type", "wrong result", "self report"]:
                with self.subTest(group=group, defect=defect):
                    run = deepcopy(self.bundle)
                    negative = record(run, neg)
                    positive = record(run, pos)
                    ev = positive["evidence"]
                    target = pos
                    if defect == "missing negative":
                        run["records"].remove(negative)
                        target = neg
                    elif defect == "duplicate":
                        run["records"].append(positive)
                    elif defect == "wrong code":
                        negative["result"]["error"]["code"] = "cancelled"
                        target = neg
                    elif defect == "missing evidence":
                        del positive["evidence"]
                    elif defect == "contradiction":
                        (ev["dsl"] if group == "PV1" else ev)["after"]["rev"]["g1"] += 1
                    elif defect == "type":
                        positive["result"]["changed"] = bool(positive["result"]["changed"])
                    elif defect == "wrong result":
                        positive["result"]["changed"] += 1
                    else:
                        positive["evidence"] = {"passed": True}
                    self.cli(run, error=target)

    def test_every_required_item_and_first_error(self):
        for case in self.plan["cases"]:
            name = case["id"]
            for key in case["required"]:
                with self.subTest(case=name, missing=key):
                    observed = deepcopy(record(self.bundle, name))
                    del observed["evidence"][key]
                    with self.assertRaises((KeyError, ValueError)):
                        judge.check_case(self.plan, case, observed, self.a3, self.cameras)
            if case["kind"] == "negative":
                with self.subTest(case=name):
                    observed = deepcopy(record(self.bundle, name))
                    observed["result"]["error"]["step"] += 1
                    with self.assertRaisesRegex(ValueError, "step"):
                        judge.check_case(self.plan, case, observed, self.a3, self.cameras)

    def test_corrupt_witness_even_with_correct_receipt(self):
        for name, path, value in [
            ("PV1.move", "dsl.vertices.0", [0, 0, 0]),
            ("PV1.unit", "json.writes", [2]),
            ("PV2.boundary_retry", "receipts.1.tx", "t11"),
            ("PV2.boundary_retry", "removed", [0, 50000]),
            ("PV2.over", "retained", 949999),
            ("PV3.reorder", "used", [1, 0, 2]),
            ("PV3.camera", "after.view_rev", 1),
            ("PV4.rollback", "root.binding.rev", 4),
            ("PV4.rollback", "root.selection_valid", 1),
            ("PV4.rollback", "staged.2.root.gs", []),
            ("PV4.race", "root.opacity", [0.2, 0.7]),
            ("PV5.undo_retry", "events.1.state.history", ["t9", "t10", "t11"]),
            ("PV5.redo", "events.0.vertices", [[1, 0, 0]]),
            ("PV6.sampled", "measurement.quality", "bounded"),
            ("PV6.open", "measurement.value", 0),
            ("PV7.flat", "frames.1.tiles.0.marker_px", [0, 0]),
            ("PV7.shaded", "frames.0.fold_rgb8",
             record(self.bundle, "PV7.flat")["evidence"]["frames"][0]["fold_rgb8"]),
            ("PV7.device_lost", "frames", record(self.bundle, "PV7.flat")["evidence"]["frames"]),
            ("PV8.reopen", "published", None),
            ("PV8.attribute_loss", "reopened", record(self.bundle, "PV8.success")["evidence"]["source"]),
            ("PV8.disk_full", "edits", ["delete"]),
            ("PV9.receipt", "counts.receipts", [30, 43, 80]),
            ("PV9.boundary", "attempts", []),
            ("PV9.image", "attempts.2.images", []),
        ]:
            with self.subTest(name=name, field=path):
                run = deepcopy(self.bundle)
                alter(record(run, name)["evidence"], path, value)
                self.cli(run, error=name)

    def test_bad_json_and_unbound_run(self):
        for raw, error in [('{"a":1,"a":1}', "duplicate"), ('[NaN]', "nonfinite"),
                           ('[1e999]', "nonfinite"), ('[Infinity]', "nonfinite"),
                           ('null', "object"), ('{"records":{}}', "array")]:
            self.cli(raw, error=error)
        for path in ["plan_sha256", "a3.manifest_sha256", "a3.inputs_sha256", "scope"]:
            run = deepcopy(self.bundle)
            alter(run, path, "0"*64)
            self.cli(run, error=path)

    def test_expected_is_not_oracle(self):
        plan = deepcopy(self.plan)
        run = deepcopy(self.bundle)
        plan["cases"][0]["expected"]["changed"] = 0
        run["records"][0]["result"]["changed"] = 0
        with self.assertRaisesRegex(ValueError, "plan.expected.changed"):
            judge.evaluate(plan, run, self.a3, self.cameras)
        path = self.tmp / "plan.json"
        path.write_text(json.dumps(plan))
        run["plan_sha256"] = baseline.digest(path.read_bytes())
        self.cli(run, "--plan", path, error="plan digest")

    def race(self):
        return deepcopy(next(c for c in self.plan["cases"] if c["id"] == "PV4.race"))

    def test_race_prefix_and_preserved_member(self):
        # Build the witness independently of mixed(), bypassing the plan digest.
        case = self.race()
        observed = deepcopy(record(self.bundle, case["id"]))
        ops = case["request"]["p"]
        ops.insert(1, deepcopy(ops[0]))
        case["pre"]["root"]["opacity"][1] = 0.91
        case["expected"]["error"]["step"] = 5
        observed["result"]["error"]["step"] = 5
        facts = observed["evidence"]
        for entry in facts["staged"]:
            entry["step"] += 1
            if len(entry["root"]["opacity"]) > 1:
                entry["root"]["opacity"][1] = 0.91
        facts["root"]["opacity"][1] = 0.91
        judge.check_case(self.plan, case, observed, self.a3, self.cameras)
        for path, forged in [
            ("result.error.step", 4), ("evidence.root.opacity.1", 0.7),
            ("evidence.root.opacity.0", 0.2), ("evidence.root.name", "moved"),
            ("evidence.root.selection_valid", True), ("evidence.after.rev.m1", 5),
            ("evidence.after.rev.g1", 7), ("evidence.after.history", ["t9"]),
        ]:
            with self.subTest(path=path):
                bad = deepcopy(observed)
                alter(bad, path, forged)
                with self.assertRaisesRegex(ValueError, "observation"):
                    judge.check_case(self.plan, case, bad, self.a3, self.cameras)
        case["expected"]["error"]["step"] = observed["result"]["error"]["step"] = 4
        with self.assertRaisesRegex(ValueError, "plan.expected.error.step"):
            judge.check_case(self.plan, case, observed, self.a3, self.cameras)

    def test_race_targets_first_read_and_live_root(self):
        for obj, column, member, value, step in [
            ("g1", "opacity", 1, 0.48, 2),  # member deleted only in the private root
            ("m1", "mesh", 2, [2, 3, 4], 1),
        ]:
            with self.subTest(obj=obj):
                case = self.race()
                state, pre, request = case["before"], case["pre"], case["request"]
                pre["concurrent"] = dict(object=obj, member=member, attribute=column, value=value)
                state["rev"]["g1"] = pre["root"]["selection"]["rev"] = 11
                read = next(op for op in request["p"] if op["args"] == ["g1", 7])
                read["args"][1] = 11
                request["p"][1:1] = [deepcopy(read), deepcopy(request["p"][0])]
                original = deepcopy(pre["root"])
                expected = deepcopy(original)
                expected[column][member] = value
                expected["selection_valid"] = obj != "g1"
                result, facts = rules.mixed(state, pre, request, None, None)
                self.assertEqual(result["error"], {"code": "stale_rev", "step": step})
                self.assertEqual(result["scene"], "rolled_back")
                self.assertEqual(facts["root"], expected)
                self.assertEqual(pre["root"], original)
                self.assertEqual(state["rev"], {"m1": 4 + (obj == "m1"), "g1": 11 + (obj == "g1")})
                self.assertEqual(state["history"], ["t9", "t10"])

    def test_race_outside_read_set(self):
        case = self.race()
        pre, request = case["pre"], case["request"]
        request["p"] = [op for op in request["p"] if op["op"] == "on" and op["args"][0] == "m1"]
        for write in (False, True):
            with self.subTest(write=write):
                state = deepcopy(case["before"])
                if write:
                    request["p"].append({"op": "rename", "args": ["kept"]})
                result, facts = rules.mixed(state, pre, request, None, None)
                self.assertEqual(result["scene"], "committed" if write else "unchanged")
                self.assertEqual(state["rev"], {"m1": 5 if write else 4, "g1": 8})
                self.assertEqual(state["history"], ["t9", "t10", "t11"] if write else ["t9", "t10"])
                self.assertEqual(facts["root"]["name"], "kept" if write else "mesh")
                self.assertEqual(facts["root"]["opacity"], [0.3, 0.7])
                self.assertFalse(facts["root"]["selection_valid"])

    def test_race_version_checks(self):
        case = self.race()
        pre, request = case["pre"], case["request"]
        state = deepcopy(case["before"])
        state["rev"]["g1"] += 1
        result, facts = rules.mixed(state, pre, request, None, None)
        self.assertEqual(result["scene"], "aborted")
        self.assertEqual(facts["staged"], [])
        self.assertEqual(state["history"], ["t9"])
        # A no-op external assignment must not create a new revision or conflict.
        pre["concurrent"]["value"] = pre["root"]["opacity"][pre["concurrent"]["member"]]
        state = deepcopy(case["before"])
        result, _ = rules.mixed(state, pre, request, None, None)
        self.assertEqual(result["scene"], "committed")
        self.assertEqual(state["history"], ["t9", "t10"])

    def test_race_invalid_change(self):
        case = self.race()
        change = case["pre"]["concurrent"]
        for bad in [True, False, {}, dict(change, extra=1), dict(change, object="g2"),
                    dict(change, object="m1"), dict(change, attribute="gs"),
                    dict(change, object="m1", attribute="mesh", value=[0, True, 1]),
                    *(dict(change, member=v) for v in (False, -1, 2, 0.5, "1")),
                    *(dict(change, value=v) for v in (False, -1, 1.01, "0.3", float("nan")))]:
            with self.subTest(change=bad):
                state = deepcopy(case["before"])
                with self.assertRaisesRegex(ValueError, "PV4.concurrent"):
                    rules.mixed(state, dict(case["pre"], concurrent=bad), case["request"], None, None)
                self.assertEqual(state, case["before"])

    def test_each_a3_parameter(self):
        path = self.tmp / "manifest.json"
        for field, value in leaves(self.a3["A4"]):
            with self.subTest(field=field):
                data = deepcopy(self.a3)
                alter(data["A4"], field, 1.2 if field == "G03.linear_red_gain" else None)
                path.write_text(json.dumps(data))
                with self.assertRaisesRegex(ValueError, "manifest.A4." + field.split(".")[0]):
                    baseline.check(path)
        # Even with the immutable parameter check removed, the numeric probe must fail.
        p = self.a3["A4"]["G03"]
        labels = self.a3["cases"]["G03-1"]["labels"]
        for field in ["linear_red_gain", "alpha_gain"]:
            with self.assertRaisesRegex(ValueError, "G03"):
                baseline.glass_probe(dict(p, **{field: 1.2}), labels)

    def test_manifest_inventory_and_references(self):
        manifest = self.tmp / "manifest.json"
        inventory = self.tmp / "inputs.sha256"
        raw = (HERE.parent / "manifest.json").read_bytes()
        listing = (HERE / "inputs.sha256").read_bytes()
        manifest.write_bytes(raw.replace(b'"linear_red_gain": 1.1', b'"linear_red_gain": 1.2'))
        self.cli(self.bundle, "--manifest", manifest, error="manifest.A4.G03.linear_red_gain")
        manifest.write_bytes(raw + b"\n")
        self.cli(self.bundle, "--manifest", manifest, error="manifest.json digest")
        inventory.write_bytes(listing[1:])
        self.cli(self.bundle, "--inventory", inventory, error="inputs.sha256 content")
        # Coordinated replacement of a file hash and its reference.
        old = listing[:64]
        manifest.write_bytes(raw.replace(old, b"0"*64))
        inventory.write_bytes(listing.replace(old, b"0"*64))
        self.cli(self.bundle, "--manifest", manifest, "--inventory", inventory,
                 error="inputs.sha256 digest")
        self.cli(self.bundle, "--inputs", self.tmp, error="A3 input paths")


if __name__ == "__main__":
    unittest.main()
