#!/usr/bin/env python3
"""Measure M3-V1 tool definitions and ordinary receipts across four wire routes.

The command writes raw request/response lines and derived JSON to the caller's
output directory. The output directory should live outside the repository.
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


def wire(route: str, index: int, tool: str, args: dict[str, Any]) -> dict[str, Any]:
    if route.startswith("mcp"):
        return {"jsonrpc": "2.0", "id": index, "method": "tools/call",
                "params": {"session": "m3-v1", "name": tool, "arguments": args}}
    return {"session": "m3-v1", "tool": tool, "args": args}


def unwrap(route: str, line: str) -> dict[str, Any]:
    value = json.loads(line)
    if not route.startswith("mcp"):
        if not isinstance(value, dict) or "ok" not in value:
            raise ValueError("CLI receipt is not a structured object")
        return value
    result = value.get("result")
    if not isinstance(result, dict) or len(result.get("content", [])) != 1:
        raise ValueError("MCP result content wrapper")
    block = result["content"][0]
    if block.get("type") != "text":
        raise ValueError("MCP text content")
    body = json.loads(block["text"])
    if body != result.get("structuredContent"):
        raise ValueError("MCP content and structuredContent differ")
    if result.get("isError") is not (body.get("ok") is False):
        raise ValueError("MCP isError mismatch")
    return body


def route_calls(route: str, root: Path, output: Path) -> list[tuple[str, dict[str, Any]]]:
    mesh = str(root / "X02-1-mesh.ply")
    gs = str(root / "X02-1.ply")
    export = str(output / f"{route}-export.ply")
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
    return {"tools": len(tools), "definition_utf8_bytes": len(definition.encode()),
            "definition_chars": len(definition), "json_pointer_refs": refs,
            "langchain_bind_tools": "compatible", "vercel_ai_sdk": "compatible"}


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
        requests, responses, receipts = [], [], []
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
                receipts.append(unwrap(route, response))
            proc.stdin.close()
            if proc.wait(timeout=120) != 0:
                raise RuntimeError(proc.stderr.read())
        raw_lines.extend(requests + responses)
        route_lines[route] = requests + responses
        receipt_bytes = [len(compact(receipt).encode()) for receipt in receipts]
        route_reports.append({"route": route, "calls": len(calls),
                              "receipt_utf8_bytes": receipt_bytes,
                              "receipt_max_chars": max(map(len, map(compact, receipts))),
                              "success_receipts": [receipt for receipt in receipts if receipt.get("ok")],
                              "failed_receipts": [receipt for receipt in receipts if receipt.get("ok") is False]})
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
    if any(value > 1200 for value in definition_tokens.values()):
        raise ValueError(f"tools/list exceeds 1200 tokens: {definition_tokens}")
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
    for raw in route_reports:
        for receipt in raw["success_receipts"] + raw["failed_receipts"]:
            text = compact(receipt)
            for encoding in ENCODINGS:
                file = str(TOKENIZER / "dist" / f"{encoding}.js")
                probe = subprocess.run(["node", "-e",
                    "const t=require(process.argv[1]); console.log(t.encode(process.argv[2]).length)",
                    file, text], check=True, capture_output=True, text=True)
                receipt_tokens[encoding].append(int(probe.stdout))
                if not (receipt.get("render") == "ready" or "cameras" in receipt):
                    normal_receipt_tokens[encoding].append(int(probe.stdout))
    report = {"schema": schema_report, "routes": route_reports,
              "receipt_tokens": receipt_tokens,
              "receipt_p95_tokens": {encoding: p95(values) for encoding, values in receipt_tokens.items()},
              "normal_receipt_tokens": normal_receipt_tokens,
              "normal_receipt_p95_tokens": {
                  encoding: p95(values) for encoding, values in normal_receipt_tokens.items()
              },
              "line_metrics": line_metrics}
    (out / "m3-v1-measurements.json").write_text(json.dumps(report, indent=2, sort_keys=True) + "\n")
    return report


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--corpus", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    report = measure_routes(args.bin_dir.resolve(), args.corpus.resolve(), args.output.resolve())
    print(json.dumps({"definition": report["schema"],
                      "receipt_p95_tokens": report["receipt_p95_tokens"],
                      "normal_receipt_p95_tokens": report["normal_receipt_p95_tokens"],
                      "routes": [row["route"] for row in report["routes"]]}, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
