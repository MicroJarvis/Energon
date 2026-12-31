import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("replay_m3_v1", HERE / "replay_m3_v1.py")
module = importlib.util.module_from_spec(spec)
assert spec.loader is not None
spec.loader.exec_module(module)


class ReplayM3V1Tests(unittest.TestCase):
    def test_p95_is_nearest_rank(self):
        self.assertEqual(module.p95([1, 2, 3, 4, 5]), 5)
        self.assertEqual(module.p95([1, 2, 3, 4]), 4)

    def test_schema_checks_retain_issue_68_forms(self):
        tools = {
            "tools": [
                {"name": "inspect", "inputSchema": {"type": "object"}},
                {"name": "eval", "inputSchema": {"properties": {
                    "p": {"oneOf": [{"type": "string"}, {"type": "array"}],
                           "examples": [[{"op": "load", "args": ["a", "mesh"]}],
                                        'load("a","mesh")']}}}},
                {"name": "tx", "inputSchema": {"required": ["key", "action", "head"]}},
                {"name": "output", "inputSchema": {"type": "object"}},
            ]
        }
        report = module.check_schema(json.dumps(tools, separators=(",", ":")))
        self.assertEqual(report["tools"], 4)
        self.assertEqual(report["json_schema_draft"], "2020-12 offline structural checks passed")
        self.assertEqual(report["json_pointer_rfc"], "6901 offline reference checks passed")
        self.assertEqual(report["langchain_bind_tools"], "not_tested")
        self.assertEqual(report["vercel_ai_sdk"], "not_tested")

    def run_invalid_report(self, report):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "report.json"
            path.write_text(json.dumps(report))
            result = subprocess.run(
                [sys.executable, str(HERE / "replay_m3_v1.py"), "--validate-report", str(path)],
                check=False,
                capture_output=True,
                text=True,
            )
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)

    @staticmethod
    def valid_report():
        return {
            "schema": {"definition_tokens": {"o200k_base": 1, "cl100k_base": 1}},
            "success_summary_max_tokens": {"o200k_base": 1, "cl100k_base": 1},
            "normal_wire_p95_tokens": {"o200k_base": 1, "cl100k_base": 1},
        }

    def test_tools_table_over_limit_exits_nonzero(self):
        report = self.valid_report()
        report["schema"]["definition_tokens"]["o200k_base"] = 1201
        self.run_invalid_report(report)

    def test_success_summary_over_limit_exits_nonzero(self):
        report = self.valid_report()
        report["success_summary_max_tokens"]["cl100k_base"] = 81
        self.run_invalid_report(report)

    def test_client_wire_p95_over_limit_exits_nonzero(self):
        report = self.valid_report()
        report["normal_wire_p95_tokens"]["o200k_base"] = 101
        self.run_invalid_report(report)


if __name__ == "__main__":
    unittest.main()
