# SPDX-License-Identifier: MIT
"""Judge one complete A4 observation bundle. Exit 0 only for a contract match."""
import argparse
from copy import deepcopy
import json
from pathlib import Path

import baseline
from baseline import HERE, PINS, decode, digest, require, same
from rules import RULES, cost

PLAN_SHA256 = "3f6d63407f7ce6015395faa58b7104d25c8e3944005f1d98c8f7c12d320878a5"
GROUPS = [f"PV{i}" for i in range(1, 10)]


def frozen(path):
    raw = path.read_bytes()
    plan = decode(raw)
    same("plan.a3", plan["a3"], PINS)
    same("plan digest", digest(raw), PLAN_SHA256)
    return plan


def check_case(plan, case, record, a3, cameras):
    name = case["id"]
    group = name.split(".")[0]
    before, pre, request = case["before"], case["pre"], case["request"]
    state = deepcopy(before)
    evidence = record.get("evidence")
    require(type(evidence) is dict, "missing or invalid observation.evidence")
    for field in case["required"]:
        require(field in evidence, f"missing observation.evidence.{field}")
    if group == "PV9":
        result, facts = cost(pre, request, plan["tools"], evidence)
    else:
        result, facts = RULES[group](state, pre, request, a3, cameras)
    facts = dict(after=state, **facts)
    if group == "PV1":
        facts = dict(json=facts, dsl=facts, json_receipt=result, dsl_receipt=result)
    # The plan's published targets are themselves checked against the transition.
    same("plan.expected", case["expected"], result)
    same("plan.kind", case["kind"], "negative" if "error" in result else "positive")
    same("plan.required", case["required"], list(facts))
    same("observation", record, dict(id=name, result=result, evidence=facts))
    return dict(id=name, kind=case["kind"], outcome=result.get("error", {}).get("code", result["scene"]))


def evaluate(plan, run, a3, cameras):
    require(type(run) is dict, "run must be an object")
    records = run.get("records")
    require(type(records) is list, "run.records must be an array")
    same("run", {k: v for k, v in run.items() if k != "records"},
         dict(schema="energon.a4.run/1", scope="contract", plan_sha256=PLAN_SHA256, a3=PINS))
    by_id = {}
    for i, record in enumerate(records):
        require(type(record) is dict and type(record.get("id")) is str, f"records[{i}].id")
        name = record["id"]
        require(name not in by_id, f"{name}: duplicate record")
        by_id[name] = record
    ids = [case["id"] for case in plan["cases"]]
    same("plan distinct cases", len(set(ids)), len(ids))
    require(set(ids) == by_id.keys(), f"missing {sorted(set(ids)-by_id.keys())}, "
            f"unexpected {sorted(by_id.keys()-set(ids))}")
    results = []
    for case in plan["cases"]:
        name = case["id"]
        try:
            results.append(check_case(plan, case, by_id[name], a3, cameras))
        except (ValueError, TypeError, KeyError, IndexError) as exc:
            raise ValueError(f"{name}: {exc}") from exc
    counts = {}
    for group in GROUPS:
        kinds = [r["kind"] for r in results if r["id"].startswith(group + ".")]
        require(set(kinds) == {"positive", "negative"}, f"{group}: missing polarity")
        counts[group] = dict(positive=kinds.count("positive"), negative=kinds.count("negative"))
    return dict(verdict="pass", groups=counts, cases=results, plan_sha256=PLAN_SHA256, a3=PINS)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("run", type=Path)
    parser.add_argument("--plan", type=Path, default=HERE / "plan.json")
    parser.add_argument("--manifest", type=Path, default=HERE.parent / "manifest.json")
    parser.add_argument("--inventory", type=Path, default=HERE / "inputs.sha256")
    parser.add_argument("--inputs", type=Path, help="also verify a freshly generated A3 directory")
    args = parser.parse_args()
    report = dict(schema="energon.a4.verdict/1", scope="contract")
    try:
        a3, cameras = baseline.check(args.manifest, args.inventory, args.inputs)
        plan = frozen(args.plan)
        raw = args.run.read_bytes()
        report.update(evaluate(plan, decode(raw), a3, cameras))
        report.update(run_sha256=digest(raw), inputs_checked=42 if args.inputs else 12)
    except (ValueError, TypeError, KeyError, IndexError, OSError, RecursionError, OverflowError) as exc:
        report.update(verdict="fail", diagnostic=str(exc))
    print(json.dumps(report, separators=(",", ":")))
    return int(report["verdict"] != "pass")


if __name__ == "__main__":
    raise SystemExit(main())
