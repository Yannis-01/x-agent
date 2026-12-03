import importlib.util
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch


source = Path(__file__).resolve().parents[2] / ".ci/mr_gate_diff.py"
spec = importlib.util.spec_from_file_location("mr_gate_diff", source)
diff = importlib.util.module_from_spec(spec)
spec.loader.exec_module(diff)


def diagnostic(path="src.rs", line=2, message="unused variable", code="unused", level="warning"):
    return {"file": path, "line": line, "column": 1, "message": message, "code": code, "level": level}


def step(*diagnostics, name="clippy", **attrs):
    return {"name": name, "component": name, "phase": "run", "status": "passed", "diagnostics": list(diagnostics),
            **attrs}


class GateComparison(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.git("init", "--quiet")
        self.git("config", "user.email", "test@example.invalid")
        self.git("config", "user.name", "test")
        self.git("config", "core.autocrlf", "false")
        self.content = "fn example() {\n    let unused = 1;\n    do_work();\n    another_call();\n}\n"
        (self.root / "src.rs").write_text(self.content)
        self.git("add", "src.rs")
        self.git("commit", "-qm", "base")
        self.base = self.git("rev-parse", "HEAD")

    def git(self, *args):
        return subprocess.check_output(["git", *args], cwd=self.root, text=True).strip()

    def compare(self, previous, current):
        return diff.compare_reports({"steps": current, "cwd": "/workspace"},
                                    {"steps": previous, "cwd": "/tmp/old-base"}, self.root, self.root, self.base)

    def test_line_shift_after_rename_preserves_existing_and_finds_new_duplicate(self):
        self.git("mv", "src.rs", "renamed.rs")
        (self.root / "renamed.rs").write_text("// heading\n" + self.content + "let another = 1;\n")
        self.git("add", "renamed.rs")
        report = self.compare([step(diagnostic("/tmp/old-base/src.rs"))],
                              [step(diagnostic("/workspace/renamed.rs", 7), diagnostic("/workspace/renamed.rs", 3))])
        self.assertEqual(report["status"], "compared")
        self.assertEqual([r["line"] for r in report["added_findings"]], [7])
        self.assertEqual([r["line"] for r in report["existing_findings"]], [3])
        self.assertEqual(report["resolved_findings"], [])

    def test_replacing_old_site_with_same_rule_at_different_site_is_new(self):
        (self.root / "src.rs").write_text(self.content.replace("    let unused = 1;\n", "") + "let other = 4;\n")
        self.git("add", "src.rs")
        report = self.compare([step(diagnostic())], [step(diagnostic(line=5))])
        self.assertEqual([r["line"] for r in report["resolved_findings"]], [2])
        self.assertEqual([r["line"] for r in report["added_findings"]], [5])
        self.assertEqual(report["existing_findings"], [])

    def test_duplicate_locationless_diagnostics_and_test_cases(self):
        old = diagnostic(None, None, "could not compile pkg", None, "error")
        case = {"name": "api::should_pass", "message": "expected 2", "status": "failed"}
        before = step(old, old, status="failed", reasonCode="command-failed", testCases=[case])
        after = step(old, status="failed", reasonCode="command-failed", testCases=[case, {"name": "skip", "status": "ignored"}])
        report = self.compare([before], [after])
        self.assertEqual(len(report["existing_findings"]), 2)
        self.assertEqual(len(report["resolved_findings"]), 1)
        self.assertEqual(report["added_findings"], [])
        self.assertEqual(report["status"], "compared")

    def test_changed_rule_severity_or_message_does_not_cancel_a_different_diagnostic(self):
        for kwargs in ({"level": "error"}, {"code": "different"}, {"message": "different"}):
            with self.subTest(kwargs=kwargs):
                report = self.compare([step(diagnostic())], [step(diagnostic(**kwargs))])
                self.assertEqual(len(report["added_findings"]), 1)
                self.assertEqual(len(report["resolved_findings"]), 1)
                self.assertEqual(report["existing_findings"], [])

    def test_partial_missing_step_and_infrastructure_results_do_not_show_false_resolutions(self):
        issue = diagnostic()
        previous = [step(issue), step(name="check", status="blocked", failureClass="network-failure"),
                    step(issue, name="gone"), step(name="policy", command="cargo --old")]
        current = [step(issue), step(issue, name="check"), step(issue, name="fresh"),
                   step(issue, name="policy", command="cargo --new")]
        report = self.compare(previous, current)
        self.assertEqual(report["status"], "partial")
        self.assertEqual({r["step"] for r in report["uncompared_steps"]}, {"gone", "fresh", "check", "policy"})
        self.assertEqual(len(report["unclassified_findings"]), 3)
        self.assertEqual(len(report["existing_findings"]), 1)
        self.assertEqual(report["added_findings"], [])
        self.assertEqual(report["resolved_findings"], [])

    def test_compatible_relative_commands_and_summary_only_code_failure(self):
        before = step(status="failed", failureClass="code-failure", reasonCode="format-failed",
                      failureSummary="file /tmp/old-base/src.rs", command="cargo fmt /tmp/old-base/src.rs")
        after = step(status="failed", failureClass="code-failure", reasonCode="format-failed",
                     failureSummary="file /workspace/src.rs", command="cargo fmt /workspace/src.rs")
        report = self.compare([before], [after])
        self.assertEqual([r["message"] for r in report["existing_findings"]], ["file src.rs"])
        with self.assertRaises(ValueError):
            self.compare([], [after])

    def test_no_comparable_steps_does_not_report_zero_new(self):
        reports = self.compare([step(status="skipped")], [step(status="skipped")])
        self.assertEqual(reports["status"], "unavailable")
        reports = self.compare([step(status="timed-out")], [step(diagnostic())])
        self.assertEqual(reports["status"], "unavailable")
        self.assertEqual(len(reports["unclassified_findings"]), 1)

    def test_many_diagnostics_reuse_changed_file_maps_across_steps(self):
        files = [f"file{i}.rs" for i in range(160)]
        paths = b"".join(b"M\0" + p.encode() + b"\0" for p in files)
        # Two insertions and a deletion exercise every boundary of the line-number lookup.
        hunks = b"@@ -0,0 +1,1 @@\n@@ -6,1 +6,0 @@\n@@ -8,0 +9,1 @@\n"
        mapped = {1: 2, 2: 3, 3: 4, 4: 5, 5: 6, 7: 7, 8: 8, 9: 10,
                  10: 11, 11: 12, 12: 13, 13: 14, 14: 15}
        old = [diagnostic(p, line) for p in files for line in mapped]
        new = [diagnostic(p, location) for p in files for location in mapped.values()]
        steps = ["check", "clippy", "doc-check"]
        def git_diff(self, *arguments, **options):
            return hunks if options.get("paths") else paths

        with patch.object(diff.StagedLocations, "diff", autospec=True, side_effect=git_diff) as git:
            result = self.compare([step(*old, name=s) for s in steps], [step(*new, name=s) for s in steps])
        self.assertEqual(len(result["existing_findings"]), len(old) * 3)
        self.assertEqual(result["added_findings"], [])
        self.assertEqual(result["resolved_findings"], [])
        self.assertEqual(git.call_count, 1 + len(files))

    def test_truncated_cargo_log_preserves_observed_findings_as_unclassified(self):
        issue = diagnostic()
        previous = [step(issue, comparisonUnavailable="基线日志不完整"), step(name="fmt")]
        current = [step(issue), step(name="fmt")]
        result = self.compare(previous, current)
        self.assertEqual(result["status"], "partial")
        self.assertEqual(result["uncompared_steps"], [{"step": "clippy", "reason": "基线日志不完整"}])
        self.assertEqual(len(result["unclassified_findings"]), 1)
        self.assertFalse(result["existing_findings"] or result["resolved_findings"] or result["added_findings"])


if __name__ == "__main__":
    unittest.main()
