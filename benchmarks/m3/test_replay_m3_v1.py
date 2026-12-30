import importlib.util
import json
from pathlib import Path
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
        self.assertEqual(report["langchain_bind_tools"], "compatible")
        self.assertEqual(report["vercel_ai_sdk"], "compatible")


if __name__ == "__main__":
    unittest.main()
