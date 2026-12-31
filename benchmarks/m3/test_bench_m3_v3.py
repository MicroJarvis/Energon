#!/usr/bin/env python3
import subprocess
import sys
import unittest
from pathlib import Path


class RssGateTests(unittest.TestCase):
    def test_deterministic_gate_cases_and_exit_codes(self) -> None:
        script = Path(__file__).with_name("bench_m3_v3.py")
        result = subprocess.run(
            [sys.executable, str(script), "--self-test-rss"],
            check=False,
            capture_output=True,
            text=True,
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("case=sampling-failure exit=1", result.stdout)
        self.assertIn("case=empty-sample exit=1", result.stdout)
        self.assertIn("case=limit-boundary exit=0 output=valid", result.stdout)
        self.assertIn("case=limit-plus-one exit=1", result.stdout)


if __name__ == "__main__":
    unittest.main()
