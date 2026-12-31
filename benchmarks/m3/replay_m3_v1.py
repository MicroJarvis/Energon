#!/usr/bin/env python3
"""Measure M3-V1 tool definitions and ordinary receipts across four wire routes.

The command writes raw request/response lines and derived JSON to the caller's
output directory. The output directory should live outside the repository. MCP
structuredContent is the canonical machine payload and remains in every MCP
response measured by this replay. Success content is a plain-text status while
error content retains the compact error evidence.
"""
from __future__ import annotations

import argparse
import json
import math
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
ROUTES = ("cli-json", "cli-pipe", "mcp-json", "mcp-pipe")
ENCODINGS = ("o200k_base", "cl100k_base")
DEEP_PATH = "d" * 151 + ".ply"
TOKENIZER = Path(os.environ.get(
    "GPT_TOKENIZER_DIR",
    "/opt/homebrew/lib/node_modules/@steipete/oracle/node_modules/gpt-tokenizer",
)).resolve()
NODE_ENCODER = r'''
const encoders = process.argv.slice(1).map(file => require(file));
require('readline').createInterface({input: process.stdin}).on('line', line => {
  const texts = JSON.parse(line);
  console.log(JSON.stringify(encoders.map(t => texts.map(s => t.encode(s).length))));
});
'''


def compact(value: Any) -> str:
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"), allow_nan=False)


def p95(values: list[int]) -> int:
    if not values:
        return 0
    return sorted(values)[max(0, math.ceil(len(values) * 0.95) - 1)]


SUMMARY_KEYS = (
    "ok", "topic", "scene", "changed", "render", "tx", "rev", "revisions", "file",
    "staged_readback", "readback", "path", "verify",
)
ERROR_SUMMARY_KEYS = (
    "ok", "topic", "scene", "code", "first_error_step", "step", "changed", "file",
    "staged_readback", "readback", "reason", "detail", "recovery",
)


def summary_from_receipt(receipt: dict[str, Any]) -> dict[str, Any]:
    keys = ERROR_SUMMARY_KEYS if receipt.get("ok") is False else SUMMARY_KEYS
    summary = {"summary": True}
    summary.update({key: receipt[key] for key in keys if key in receipt})
    if isinstance(summary.get("path"), str):
        summary["path"] = summary["path"].replace("\\", "/").rsplit("/", 1)[-1]
    return summary


def success_content_from_receipt(receipt: dict[str, Any]) -> str:
    scene = receipt.get("scene")
    return f"ok:{scene}" if isinstance(scene, str) else "ok"


def client_budget_line(route: str, response_line: str) -> str:
    """Measure the complete client envelope, including MCP structuredContent."""
    return response_line


def wire(route: str, index: int, tool: str, args: dict[str, Any]) -> dict[str, Any]:
    if route.startswith("mcp"):
        return {"jsonrpc": "2.0", "id": index, "method": "tools/call",
                "params": {"session": "m3-v1", "name": tool, "arguments": args}}
    return {"session": "m3-v1", "tool": tool, "args": args}


def decode_response(route: str, line: str) -> tuple[dict[str, Any], dict[str, Any]]:
    value = json.loads(line)
    if not route.startswith("mcp"):
        if not isinstance(value, dict) or "ok" not in value:
            raise ValueError("CLI receipt is not a structured object")
        return value, summary_from_receipt(value)
    result = value.get("result")
    if not isinstance(result, dict) or len(result.get("content", [])) != 1:
        raise ValueError("MCP result content wrapper")
    block = result["content"][0]
    if block.get("type") != "text":
        raise ValueError("MCP text content")
    content_text = block["text"]
    body = result.get("structuredContent")
    if not isinstance(body, dict):
        raise ValueError("MCP receipt object")
    is_error = body.get("ok") is False
    if not is_error:
        if "isError" in result:
            raise ValueError("successful MCP result must omit isError")
        if content_text != success_content_from_receipt(body):
            raise ValueError("MCP success content differs from structured receipt")
        return body, content_text
    if result.get("isError") is not True:
        raise ValueError("MCP error result must set isError")
    try:
        summary = json.loads(content_text)
    except json.JSONDecodeError as exc:
        raise ValueError("MCP error content must be JSON evidence") from exc
    if summary == body:
        raise ValueError("MCP content repeats complete structuredContent")
    expected = summary_from_receipt(body)
    if summary != expected:
        raise ValueError("MCP content summary differs from structured receipt")
    return body, summary


def route_calls(route: str, root: Path, output: Path) -> list[tuple[str, dict[str, Any]]]:
    mesh = str(root / "X02-1-mesh.ply")
    gs = str(root / "X02-1.ply")
    export = f"{route}-export.ply"
    load_json = [
        {"op": "load", "args": [mesh, "mesh"]},
        {"op": "load", "args": [gs, "gs", "world"]},
    ]
    edit_json = [{"op": "on", "args": ["m1", 1]}, {"op": "move_x", "args": [0.01]}]
    if route.endswith("pipe"):
        load: Any = f'load({json.dumps(mesh)},"mesh")|load({json.dumps(gs)},"gs","world")'
        edit: Any = 'on("m1",1)|move_x(0.01)'
    else:
        load, edit = load_json, edit_json
    return [
        ("eval", {"key": "load", "p": load}),
        ("eval", {"key": "edit", "p": edit}),
        ("inspect", {"topic": "receipt", "id": "edit"}),
        ("output", {"key": "render", "kind": "render",
                     "at": {"m1": 2, "g1": 1}, "scene_rev": 1,
                     "q": {"mode": "hybrid", "tile": 384,
                           "views": ["front", "right", "back", "left"]}}),
        ("output", {"key": "export", "kind": "export", "at": {"m1": 2},
                     "scene_rev": 1, "q": {"path": export, "verify": "mesh-v1"}}),
        ("inspect", {"topic": "receipt", "id": "export"}),
        ("output", {"key": "deep-export", "kind": "export", "at": {"m1": 2},
                     "scene_rev": 1, "q": {"path": DEEP_PATH, "verify": "mesh-v1"}}),
    ]


def tool_definition(value: dict[str, Any]) -> str:
    if value.get("jsonrpc") == "2.0":
        tools = value["result"]["tools"]
    else:
        tools = value["tools"]
    if [tool.get("name") for tool in tools] != ["inspect", "eval", "tx", "output"]:
        raise ValueError("unexpected tool set")
    return compact({"tools": tools})


def check_schema(definition: str) -> dict[str, Any]:
    value = json.loads(definition)
    tools = value["tools"]
    eval_schema = tools[1]["inputSchema"]
    p = eval_schema["properties"]["p"]
    tx = tools[2]["inputSchema"]
    if "oneOf" not in p or len(p["oneOf"]) != 2:
        raise ValueError("eval p must expose string and JSON array forms")
    examples = p.get("examples", [])
    if not (isinstance(examples, list) and len(examples) == 2
            and isinstance(examples[0], list) and isinstance(examples[1], str)):
        raise ValueError("eval p examples must contain JSON array and DSL pipe")
    if tx.get("required") != ["key", "action", "head"]:
        raise ValueError("tx fields changed")
    if "$anchor" in definition or '"#s"' in definition:
        raise ValueError("non-standard schema anchor")
    refs = []
    def visit(node: Any) -> None:
        if isinstance(node, dict):
            if "$ref" in node:
                refs.append(node["$ref"])
            for item in node.values():
                visit(item)
        elif isinstance(node, list):
            for item in node:
                visit(item)
    visit(value)
    if refs and any(ref != "#/properties/key" for ref in refs):
        raise ValueError("non-standard JSON Pointer")
    return {
        "tools": len(tools),
        "definition_utf8_bytes": len(definition.encode()),
        "definition_chars": len(definition),
        "json_pointer_refs": refs,
        "json_schema_draft": "2020-12 offline structural checks passed",
        "json_pointer_rfc": "6901 offline reference checks passed",
        "langchain_bind_tools": "not_tested",
        "vercel_ai_sdk": "not_tested",
    }


def measure_routes(bin_dir: Path, corpus: Path, out: Path) -> dict[str, Any]:
    out.mkdir(parents=True, exist_ok=True)
    raw_lines: list[str] = []
    route_reports: list[dict[str, Any]] = []
    route_lines: dict[str, list[str]] = {}
    definition = None
    for route in ROUTES:
        binary = bin_dir / ("energon-mcp" if route.startswith("mcp") else "energon")
        if not binary.is_file():
            raise FileNotFoundError(binary)
        calls = route_calls(route, corpus, out)
        requests, responses, response_lines, receipts, summaries = [], [], [], [], []
        with tempfile.TemporaryDirectory(prefix=f"m3-v1-{route}-") as work:
            proc = subprocess.Popen([str(binary)], cwd=work, stdin=subprocess.PIPE,
                                    stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
            assert proc.stdin is not None and proc.stdout is not None
            index = 0
            if route.startswith("mcp"):
                index += 1
                request = {"jsonrpc": "2.0", "id": index, "method": "tools/list"}
                proc.stdin.write(compact(request) + "\n")
                proc.stdin.flush()
                response = proc.stdout.readline().strip()
                requests.append(compact(request)); responses.append(response)
                definition = tool_definition(json.loads(response)["result"])
            else:
                index += 1
                request = wire(route, index, "inspect", {"topic": "core"})
                proc.stdin.write(compact(request) + "\n")
                proc.stdin.flush()
                response = proc.stdout.readline().strip()
                requests.append(compact(request)); responses.append(response)
                core = json.loads(response)
                definition = tool_definition({"tools": core["tools"]})
            for tool, args in calls:
                index += 1
                request = wire(route, index, tool, args)
                encoded = compact(request)
                proc.stdin.write(encoded + "\n")
                proc.stdin.flush()
                response = proc.stdout.readline().strip()
                if not response:
                    raise RuntimeError(f"empty response for {route} {tool}")
                requests.append(encoded); responses.append(response)
                receipt, summary = decode_response(route, response)
                receipts.append(receipt)
                summaries.append(summary)
                response_lines.append(response)
            proc.stdin.close()
            if proc.wait(timeout=120) != 0:
                raise RuntimeError(proc.stderr.read())
        raw_lines.extend(requests + responses)
        route_lines[route] = requests + responses
        receipt_bytes = [len(compact(receipt).encode()) for receipt in receipts]
        route_reports.append({"route": route, "calls": len(calls),
                              "receipt_utf8_bytes": receipt_bytes,
                              "receipt_max_chars": max(map(len, map(compact, receipts))),
                              "receipts": receipts,
                              "call_tools": [tool for tool, _ in calls],
                              "success_receipts": [receipt for receipt in receipts if receipt.get("ok")],
                              "failed_receipts": [receipt for receipt in receipts if receipt.get("ok") is False],
                              "summaries": summaries,
                              "response_lines": response_lines})
        (out / f"{route}.jsonl").write_text("\n".join(requests + responses) + "\n")
    if definition is None:
        raise RuntimeError("no tool definition")
    schema_report = check_schema(definition)
    (out / "tools.json").write_text(definition + "\n")
    encoder_files = [str(TOKENIZER / "dist" / f"{encoding}.js") for encoding in ENCODINGS]
    if not all(Path(path).is_file() for path in encoder_files):
        raise FileNotFoundError("set GPT_TOKENIZER_DIR to the offline gpt-tokenizer package")
    encoder = subprocess.Popen(["node", "-e", NODE_ENCODER, *encoder_files], stdin=subprocess.PIPE,
                               stdout=subprocess.PIPE, text=True)
    assert encoder.stdin is not None and encoder.stdout is not None
    encoder.stdin.write(json.dumps(raw_lines + [definition], ensure_ascii=False) + "\n")
    encoder.stdin.flush()
    counts = json.loads(encoder.stdout.readline())
    encoder.stdin.close(); encoder.wait(timeout=30)
    line_metrics = {"utf8_bytes": [len(line.encode()) for line in raw_lines],
                    "chars": [len(line) for line in raw_lines]}
    line_metrics.update({f"tokens_{encoding}": values[:-1]
                         for encoding, values in zip(ENCODINGS, counts)})
    definition_tokens = {encoding: values[-1] for encoding, values in zip(ENCODINGS, counts)}
    schema_report["definition_tokens"] = definition_tokens
    schema_report["character_upper_bound"] = 4800
    if schema_report["definition_utf8_bytes"] > schema_report["character_upper_bound"]:
        raise ValueError("tools/list exceeds the character upper bound")
    offset = 0
    for report in route_reports:
        count = len(route_lines[report["route"]])
        report["request_response_tokens"] = {
            encoding: sum(line_metrics[f"tokens_{encoding}"][offset:offset + count])
            for encoding in ENCODINGS
        }
        offset += count
    receipt_tokens = {encoding: [] for encoding in ENCODINGS}
    normal_receipt_tokens = {encoding: [] for encoding in ENCODINGS}
    summary_tokens = {encoding: [] for encoding in ENCODINGS}
    normal_wire_tokens = {encoding: [] for encoding in ENCODINGS}
    success_summary_tokens = {encoding: [] for encoding in ENCODINGS}
    deep_wire_tokens = {encoding: [] for encoding in ENCODINGS}
    deep_summary_tokens = {encoding: [] for encoding in ENCODINGS}
    for raw in route_reports:
        for receipt, summary, wire_line, tool in zip(
                raw["receipts"],
                raw["summaries"], raw["response_lines"], raw["call_tools"]):
            text = compact(receipt)
            summary_text = compact(summary)
            for encoding in ENCODINGS:
                file = str(TOKENIZER / "dist" / f"{encoding}.js")
                probe = subprocess.run(
                    ["node", "-e",
                     "const t=require(process.argv[1]); console.log(t.encode(process.argv[2]).length)",
                     file, text], check=True, capture_output=True, text=True)
                receipt_count = int(probe.stdout)
                receipt_tokens[encoding].append(receipt_count)
                probe = subprocess.run(
                    ["node", "-e",
                     "const t=require(process.argv[1]); console.log(t.encode(process.argv[2]).length)",
                     file, summary_text], check=True, capture_output=True, text=True)
                summary_count = int(probe.stdout)
                summary_tokens[encoding].append(summary_count)
                is_deep_path = len(receipt.get("path", "")) == len(DEEP_PATH)
                if receipt.get("ok") and not is_deep_path:
                    success_summary_tokens[encoding].append(summary_count)
                if receipt.get("ok") and is_deep_path:
                    deep_summary_tokens[encoding].append(summary_count)
                if tool in ("eval", "output") and receipt.get("ok") and not (receipt.get("render") == "ready" or "cameras" in receipt) and not is_deep_path:
                    normal_receipt_tokens[encoding].append(receipt_count)
                    wire_probe = subprocess.run(
                        ["node", "-e",
                         "const t=require(process.argv[1]); console.log(t.encode(process.argv[2]).length)",
                         file, client_budget_line(raw["route"], wire_line)],
                        check=True, capture_output=True, text=True)
                    normal_wire_tokens[encoding].append(int(wire_probe.stdout))
                if tool == "output" and receipt.get("ok") and is_deep_path:
                    wire_probe = subprocess.run(
                        ["node", "-e",
                         "const t=require(process.argv[1]); console.log(t.encode(process.argv[2]).length)",
                         file, client_budget_line(raw["route"], wire_line)],
                        check=True, capture_output=True, text=True)
                    deep_wire_tokens[encoding].append(int(wire_probe.stdout))
    wire_p95 = {encoding: p95(values) for encoding, values in normal_wire_tokens.items()}
    report = {"schema": schema_report, "routes": route_reports,
              "receipt_tokens": receipt_tokens,
              "receipt_p95_tokens": {encoding: p95(values) for encoding, values in receipt_tokens.items()},
              "normal_receipt_tokens": normal_receipt_tokens,
              "normal_receipt_p95_tokens": {
                  encoding: p95(values) for encoding, values in normal_receipt_tokens.items()
              },
              "summary_tokens": summary_tokens,
              "success_summary_tokens": success_summary_tokens,
              "success_summary_max_tokens": {
                  encoding: max(values, default=0) for encoding, values in success_summary_tokens.items()
              },
              "normal_wire_tokens": normal_wire_tokens,
              "normal_wire_p95_tokens": wire_p95,
              "deep_path_pressure": {
                  "path_chars": len(DEEP_PATH),
                  "wire_tokens": deep_wire_tokens,
                  "wire_max_tokens": {
                      encoding: max(values, default=0)
                      for encoding, values in deep_wire_tokens.items()
                  },
                  "summary_tokens": deep_summary_tokens,
                  "summary_max_tokens": {
                      encoding: max(values, default=0)
                      for encoding, values in deep_summary_tokens.items()
                  },
              },
              "line_metrics": line_metrics}
    (out / "m3-v1-measurements.json").write_text(json.dumps(report, indent=2, sort_keys=True) + "\n")
    enforce_thresholds(report)
    return report


def enforce_thresholds(report: dict[str, Any]) -> None:
    definition_tokens = report["schema"]["definition_tokens"]
    if any(value > 1200 for value in definition_tokens.values()):
        raise ValueError(f"tools/list exceeds 1200 tokens: {definition_tokens}")
    success_summary = report["success_summary_max_tokens"]
    if any(value > 80 for value in success_summary.values()):
        raise ValueError(f"success summary exceeds 80 tokens: {success_summary}")
    wire_p95 = report["normal_wire_p95_tokens"]
    if any(value > 100 for value in wire_p95.values()):
        raise ValueError(f"normal client wire P95 exceeds 100 tokens: {wire_p95}")


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--bin-dir", type=Path)
    parser.add_argument("--corpus", type=Path)
    parser.add_argument("--output", type=Path)
    parser.add_argument("--validate-report", type=Path)
    args = parser.parse_args()
    if args.validate_report is not None:
        enforce_thresholds(json.loads(args.validate_report.read_text()))
        return 0
    if args.bin_dir is None or args.corpus is None or args.output is None:
        parser.error("--bin-dir, --corpus and --output are required for a replay")
    report = measure_routes(args.bin_dir.resolve(), args.corpus.resolve(), args.output.resolve())
    print(json.dumps({"definition": report["schema"],
                      "receipt_p95_tokens": report["receipt_p95_tokens"],
                      "success_summary_max_tokens": report["success_summary_max_tokens"],
                      "normal_wire_p95_tokens": report["normal_wire_p95_tokens"],
                      "deep_path_pressure": report["deep_path_pressure"],
                      "routes": [row["route"] for row in report["routes"]]}, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
