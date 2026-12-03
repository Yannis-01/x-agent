import importlib.util
import json
from pathlib import Path
import tempfile
import unittest


path = Path(__file__).resolve().parents[2] / ".ci/mr_report.py"
spec = importlib.util.spec_from_file_location("mr_report", path)
report = importlib.util.module_from_spec(spec)
spec.loader.exec_module(report)


def finding(message, line=10):
    return {"code": "BM004", "path": "src/lib.rs", "location": {"start_line": line}, "message": message}


class MrQualityReport(unittest.TestCase):
    def setUp(self):
        self.metric = {
            "metrics": [{"id": "duplication.code_ratio", "value": 0.15, "unit": "ratio"}],
            "findings": [finding("added issue"), finding("old issue", 30)],
        }
        self.comp = {
            "status": "compared", "base_sha": "a" * 40,
            "added_findings": [finding("added issue")], "existing_findings": [finding("old issue", 30)],
            "resolved_findings": [finding("fixed issue")], "metric_deltas": {"duplication.code_ratio": 0.015},
        }

    def test_classifies_individual_issues_in_same_file_and_folds_only_stock(self):
        body = "\n".join(report.metric_section(self.metric, self.comp))
        visible, folded = body.split("<details>")
        for value in ("a" * 40, "新增 1 项", "已解决 1 项", "added issue", "fixed issue", "+1.5 个百分点"):
            self.assertIn(value, visible)
        self.assertNotIn("old issue", visible)
        self.assertNotIn("15%", visible)
        self.assertIn("old issue", folded)
        self.assertIn("15%", folded)
        self.assertTrue(folded.endswith("</details>"))

    def test_valid_zero_change_and_unavailable_baseline_are_distinct(self):
        self.comp.update(added_findings=[], resolved_findings=[], metric_deltas={"duplication.code_ratio": 0})
        unchanged = "\n".join(report.metric_section(self.metric, self.comp))
        self.assertIn("新增 0 项", unchanged)
        self.assertIn("没有变化", unchanged)
        for comp in ({}, {"status": "unavailable", "reason": "config mismatch"}, {"status": "compared"}):
            with self.subTest(comp=comp):
                output = "\n".join(report.metric_section(self.metric, comp))
                visible, folded = output.split("<details>")
                self.assertIn("本次未比较", visible)
                self.assertIn("old issue", visible)
                self.assertNotIn("新增 0 项", visible)
                self.assertNotIn("存量问题（", folded)

    def test_gate_hits_are_scanned_findings_not_new_issues(self):
        gate = {"steps": [
            {"phase": "run", "component": "clippy", "status": "failed", "diagnostics": [
                {"file": "src/helper.rs", "line": 4, "message": "second"},
                {"file": "src/lib.rs", "line": 10, "message": "first"},
            ]},
            {"phase": "run", "component": "custom", "status": "failed", "reasonCode": "exit", "why": "failed test"},
        ]}
        output = "\n".join(report.gate_section(gate, {"mode": "packages", "packages": ["core"]}, 1, {"src/lib.rs"}))
        self.assertIn("命中 3 项，是否新增待核实", output)
        self.assertIn("1 个包", output)
        self.assertIn("src/lib.rs:10（变更文件）", output)
        self.assertLess(output.index("first"), output.index("second"))
        self.assertIn("failed test", output)
        self.assertNotIn("存量", output)
        self.assertNotIn("新增 0 项", output)
        self.assertIn("全仓检查", "\n".join(report.gate_section(gate, {"mode": "workspace"}, 1, set())))

    def test_large_reports_preserve_folding_and_cannot_inject_markup(self):
        issue = finding("<details open>|" + "long message " * 80)
        for key in ("added_findings", "existing_findings", "resolved_findings"):
            self.comp[key] = [issue] * 700
        body = "\n".join(report.metric_section(self.metric, self.comp))
        self.assertLess(len(body), 25000)
        self.assertEqual(body.count("<details"), 1)
        self.assertNotIn("<details open", body)
        self.assertIn("&lt;details open&gt;", body)
        self.assertTrue(body.endswith("</details>"))
        self.assertIn("metric-comparison.json", body)

    def test_gate_startup_error_keeps_independent_current_metric_comparison(self):
        with tempfile.TemporaryDirectory() as temp:
            out = Path(temp)
            (out / "metric.json").write_text(json.dumps(self.metric), encoding="utf-8")
            (out / "metric-comparison.json").write_text(json.dumps(self.comp), encoding="utf-8")
            body = report.render(out, None, None, "工具准备失败（退出码 38）。")
        self.assertIn("summary_owns_counts=1", body)
        self.assertNotIn("gate_dur=0", body)
        self.assertIn("工具准备失败（退出码 38）", body)
        self.assertIn("新增 1 项", body)
        self.assertNotIn("退出码 `None`", body)


if __name__ == "__main__":
    unittest.main()
