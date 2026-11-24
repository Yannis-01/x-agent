"""验证依赖报告完整性和发布门禁，不访问外网。"""

import json
import os
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from dependency_gate import GateError, build_report, main  # noqa: E402


SOURCE = "registry+https://github.com/rust-lang/crates.io-index"
LOCKFILE = f"""version = 4
[[package]]
name = "codeagent"
version = "0.1.0"
[[package]]
name = "example"
version = "1.2.3"
source = "{SOURCE}"
""".encode()


def audit_output(*findings):
    rules, results = [], []
    for index, (level, score) in enumerate(findings):
        rule_id = f"RUSTSEC-2000-{index:04}"
        properties = {"tags": ["security", "vulnerability" if level == "error" else "warning"]}
        if score is not None:
            properties["security-severity"] = score
        rules.append({"id": rule_id, "properties": properties})
        results.append({
            "ruleId": rule_id,
            "level": level,
            "message": {"text": f"example 1.2.3 has a finding for {rule_id}"},
        })
    return {"version": "2.1.0", "runs": [{
        "tool": {"driver": {"name": "cargo-audit", "version": "0.22.2", "rules": rules}},
        "results": results,
    }]}


def metadata(license_expression="MIT OR Apache-2.0", license_file=None):
    return {"packages": [
        {"name": "codeagent", "version": "0.1.0", "source": None, "license": None, "license_file": None},
        {"name": "example", "version": "1.2.3", "source": SOURCE, "license": license_expression,
         "license_file": license_file},
    ]}


class DependencyGate(unittest.TestCase):
    def test_high_and_critical_block_and_record_moderate_and_unscored(self):
        result = build_report(
            LOCKFILE, metadata(),
            audit_output(("error", "9.0"), ("error", "7.0"), ("error", "6.9"),
                         ("error", None), ("warning", None)),
            "a" * 40, 1,
        )
        self.assertEqual(result["status"], "blocked")
        self.assertEqual(result["blocking_findings"], 2)
        self.assertEqual([entry["severity"] for entry in result["findings"]],
                         ["critical", "high", "medium", "unknown", "informational"])
        self.assertEqual(result["requires_review"], 3)
        self.assertEqual(len(result["lockfile_sha256"]), 64)

    def test_moderate_unknown_and_undeclared_licenses_are_visible_without_blocking(self):
        result = build_report(LOCKFILE, metadata(None), audit_output(("error", "4.0"), ("error", None)),
                              "b" * 40, 1)
        self.assertEqual(result["status"], "passed")
        self.assertEqual(result["requires_review"], 3)
        self.assertEqual(result["licenses"][0]["declaration"], "missing")
        result = build_report(LOCKFILE, metadata(None, "/absolute/private/path/LICENSE"), audit_output(),
                              "b" * 40, 0)
        self.assertEqual(result["licenses"][0]["declaration"], "license_file")
        self.assertNotIn("/absolute/private", str(result))

    def test_scan_failure_incomplete_license_data_and_invalid_score_fail_closed(self):
        for output, status, packages in [
            (audit_output(), 2, metadata()),
            (audit_output(("error", "8.0")), 0, metadata()),
            (audit_output(("error", "NaN")), 1, metadata()),
            (audit_output(("error", "10.1")), 1, metadata()),
            ({"version": "2.1.0", "runs": []}, 0, metadata()),
            (audit_output(), 0, {"packages": []}),
        ]:
            with self.subTest(output=output, status=status, packages=packages):
                with self.assertRaises(GateError):
                    build_report(LOCKFILE, packages, output, "c" * 40, status)

    def test_blocked_scan_writes_the_release_report(self):
        previous_dir = Path.cwd()
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            lock = root / "Cargo.lock"
            lock.write_bytes(LOCKFILE)
            report_path = root / "reports" / "dependency-review.json"
            os.chdir(root)
            try:
                with (
                    patch.object(sys, "argv", ["dependency_gate", "--db", str(root),
                                               "--out", str(report_path)]),
                    patch("dependency_gate.subprocess.check_output", return_value="d" * 40),
                    patch("dependency_gate.run_json", side_effect=[
                        (audit_output(("error", "7.0")), 1), (metadata(), 0),
                    ]),
                    patch("builtins.print"),
                ):
                    self.assertEqual(main(), 1)
            finally:
                os.chdir(previous_dir)
            report = json.loads(report_path.read_text(encoding="utf-8"))
            self.assertEqual(report["status"], "blocked")
            self.assertEqual(report["findings"][0]["severity"], "high")


if __name__ == "__main__":
    unittest.main()
