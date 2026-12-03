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

    def test_gate_without_valid_baseline_shows_current_hits_without_classifying_them(self):
        gate = {"steps": [
            {"phase": "run", "component": "clippy", "status": "failed", "diagnostics": [
                {"file": "src/helper.rs", "line": 4, "message": "second"},
                {"file": "src/lib.rs", "line": 10, "message": "first"},
            ]},
            {"phase": "run", "component": "custom", "status": "failed", "reasonCode": "exit", "why": "failed test"},
        ]}
        output = "\n".join(report.gate_section(gate, {"mode": "packages", "packages": ["core"]}, 1, {"src/lib.rs"}))
        self.assertIn("本次 BotGate 未比较", output)
        self.assertIn("命中 3 项（待分类）", output)
        self.assertIn("1 个包", output)
        self.assertIn("src/lib.rs:10（变更文件）", output)
        self.assertLess(output.index("first"), output.index("second"))
        self.assertIn("failed test", output)
        self.assertNotIn("存量", output)
        self.assertNotIn("新增 0 项", output)
        self.assertIn("全仓检查", "\n".join(report.gate_section(gate, {"mode": "workspace"}, 1, set())))

    def test_native_gate_comparison_lists_added_and_resolved_and_folds_only_stock(self):
        def entry(message, line):
            return {"step": "check", "code": "dead_code", "message": message, "path": "src/lib.rs", "line": line}

        current = {"steps": [{"phase": "run", "name": "check", "status": "failed",
                              "diagnostics": [{"message": "new warning"}, {"message": "old warning"}]}]}
        gate_comp = {"status": "compared", "base_sha": "b" * 40, "added_findings": [entry("new warning", 30)],
                     "existing_findings": [entry("old warning", 51)], "resolved_findings": [entry("gone warning", 73)]}
        with tempfile.TemporaryDirectory() as temp:
            out = Path(temp)
            (out / "report.json").write_text(json.dumps(current), encoding="utf-8")
            (out / "gate-comparison.json").write_text(json.dumps(gate_comp), encoding="utf-8")
            body = report.render(out, 1, 5).split("### BotGate")[1]
        visible, stock = body.split("<details>")
        for item in ("b" * 40, "新增 1 项", "已解决 1 项", "new warning", "gone warning", "BotGate 退出码 `1`"):
            self.assertIn(item, visible)
        self.assertNotIn("待分类", visible)
        self.assertNotIn("old warning", visible)
        self.assertIn("BotGate 存量问题（1 项）", stock)
        self.assertIn("src/lib.rs:51", stock)
        self.assertIn("old warning", stock)
        self.assertTrue(stock.endswith("</details>"))

    def test_partial_gate_comparison_keeps_unknown_visible_and_distinguishes_complete_zero(self):
        current = {"steps": []}
        comp = {"status": "partial", "base_sha": "b" * 40, "added_findings": [], "existing_findings": [],
                "resolved_findings": [], "uncompared_steps": [{"step": "clippy", "reason": "检查超时"}],
                "unclassified_findings": [{"step": "clippy", "message": "unchecked warning"}]}
        partial = "\n".join(report.gate_section(current, {}, 1, set(), comparison=comp))
        for item in ("已比较的检查中，新增 0 项", "部分检查未比较", "检查超时", "1 项待分类", "unchecked warning"):
            self.assertIn(item, partial)
        self.assertNotIn("<details>", partial)
        comp["status"] = "compared"
        complete = "\n".join(report.gate_section(current, {}, 0, set(), comparison=comp))
        self.assertIn("新增 0 项 · 已解决 0 项 · 存量 0 项", complete)
        self.assertNotIn("未比较", complete)
        comp["base_sha"] = ""
        unavailable = "\n".join(report.gate_section(current, {}, 0, set(), comparison=comp))
        self.assertIn("本次 BotGate 未比较", unavailable)
        self.assertNotIn("新增 0 项", unavailable)

    def test_gate_stage_counts_use_current_comparison_and_fall_back_for_uncompared_steps(self):
        def step(name, count):
            return {"phase": "run", "name": name, "status": "failed",
                    "diagnostics": [{"message": f"summary {n}"} for n in range(count)]}

        current = {"steps": [step("clippy", 2), step("fmt", 1), step("doc-check", 2), step("check", 1)]}
        comparison = {"status": "partial", "base_sha": "c" * 40,
                      "added_findings": [{"step": "clippy"}] * 3, "existing_findings": [{"step": "clippy"}] * 5,
                      "resolved_findings": [{"step": "clippy"}] * 4 + [{"step": "fmt"}],
                      "unclassified_findings": [{"step": "check"}] * 3,
                      "uncompared_steps": [{"step": "doc-check", "reason": "timeout"},
                                           {"step": "check", "reason": "missing base step"}]}
        body = "\n".join(report.gate_section(current, {}, 1, set(), comparison=comparison))
        for name, expected in (("clippy", 8), ("fmt", 0), ("doc-check", 2), ("check", 3)):
            self.assertIn(f"| {name} | failed | {expected} | 0s |", body)
        self.assertIn("新增 3 项 · 已解决 5 项 · 存量 5 项", body)

    def test_large_reports_preserve_folding_and_cannot_inject_markup(self):
        issue = finding("<details open>|" + "long message " * 80)
        gate_issue = {"step": "clippy", "message": issue["message"], "path": "src/lib.rs", "line": 22}
        gate = {"status": "compared", "base_sha": "b" * 40}
        for key in ("added_findings", "existing_findings", "resolved_findings"):
            self.comp[key] = [issue] * 700
            gate[key] = [gate_issue] * 700
        body = "\n".join(report.metric_section(self.metric, self.comp) +
                         report.gate_section({"steps": []}, {}, 0, set(), comparison=gate))
        self.assertLess(len(body), 44000)
        self.assertEqual(body.count("<details"), 2)
        self.assertEqual(body.count("</details>"), 2)
        self.assertNotIn("<details open", body)
        self.assertIn("&lt;details open&gt;", body)
        self.assertTrue(body.endswith("</details>"))
        self.assertIn("metric-comparison.json", body)
        self.assertIn("gate-comparison.json", body)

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
