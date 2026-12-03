import importlib.util
import json
from pathlib import Path
import tempfile
import unittest


path = Path(__file__).resolve().parents[2] / ".ci/mr_report.py"
spec = importlib.util.spec_from_file_location("mr_report", path)
report = importlib.util.module_from_spec(spec)
spec.loader.exec_module(report)


def comparison():
    return {"status": "compared", "base_sha": "a" * 40, "added_findings": [],
            "existing_findings": [], "resolved_findings": []}


def issue(message, step="clippy"):
    return {"step": step, "code": "lint", "path": "src/lib.rs", "line": 42, "message": message}


def run_step(name, status="passed", **extra):
    return {"phase": "run", "name": name, "component": name, "status": status, "durationMs": 1200, **extra}


class MrQualityReport(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.path = Path(temp.name)
        self.raw = {"steps": [run_step("fmt"), run_step("check"), run_step("clippy", "failed"), run_step("doc-check")]}
        self.gate = comparison()
        self.metric = {"metrics": [{"id": "duplication.code_ratio", "value": 0.15, "unit": "ratio"}], "findings": []}
        self.metric_comp = dict(comparison(), metric_deltas={"duplication.code_ratio": 0})

    def render(self, gate_rc=1, warning=""):
        for name, data in (("report", self.raw), ("gate-comparison", self.gate),
                           ("metric", self.metric), ("metric-comparison", self.metric_comp)):
            (self.path / f"{name}.json").write_text(json.dumps(data), encoding="utf-8")
        result = report.render(self.path, gate_rc, 5, warning)
        header, _, content = result.partition("\n\n")
        self.assertIn("review_table=1", header)
        self.assertIn("summary_owns_counts=1", header)
        table, _, details = content.partition("\n\n")
        for row in table.splitlines():
            self.assertEqual(len(row.split("|")), 7, row)
        self.assertEqual(details.count("<details>"), details.count("</details>"))
        self.assertNotIn("<details open", details)
        return table, details

    def test_duplication_values_and_limits_stay_in_main_row_when_unchanged(self):
        self.metric["metrics"] = [
            {"id": "duplication.code_ratio", "value": 0.116993, "unit": "ratio", "status": "available"},
            {"id": "duplication.file_exact_ratio", "value": 0.107393, "unit": "ratio", "status": "available"}]
        self.metric["quality_targets"] = [
            {"id": "max_code_duplication_ratio", "metric_id": "duplication.code_ratio",
             "operator": "max", "target": 0.15, "status": "passed"},
            {"id": "max_file_duplication_ratio", "metric_id": "duplication.file_exact_ratio",
             "operator": "max", "target": 0.04, "status": "exceeded"}]
        finding = {"stable_subject": "quality-target:max_file_duplication_ratio", "code": "BM005"}
        self.metric_comp["existing_findings"] = [finding]
        table, details = self.render()
        self.assertIn("| BotMetric | 全仓度量 · 代码重复率 11.70% / 上限 15%；"
                      "文件重复率 10.74% / 上限 4%（存量超限） | 🟢 0 | 1 | — |", table)
        self.assertNotIn("全仓指标变化", details)
        self.metric_comp.update(existing_findings=[], added_findings=[finding])
        self.metric["quality_targets"][1]["target"] = 0.075
        table, _ = self.render()
        self.assertIn("文件重复率 10.74% / 上限 7.5%（新增超限） | 🔴 1 | 0", table)
        self.metric_comp = {"status": "unavailable"}
        table, _ = self.render()
        self.assertIn("文件重复率 10.74% / 上限 7.5%（超限） | 🔴 未能比较 | —", table)

    def test_unavailable_duplication_metric_is_distinct_from_zero(self):
        self.metric["metrics"] = [
            {"id": "duplication.code_ratio", "value": 0, "unit": "ratio"},
            {"id": "duplication.file_exact_ratio", "value": 0, "unit": "ratio", "status": "unavailable"}]
        table, _ = self.render()
        self.assertIn("代码重复率 0.00% / 上限 —；文件重复率 — / 上限 —", table)
        self.metric.update(metrics=42, quality_targets=42)
        table, _ = self.render()
        self.assertIn("代码重复率 — / 上限 —；文件重复率 — / 上限 — | 🔴 未能比较", table)

    def test_wiki_uses_confirmed_stock_and_keeps_all_locations(self):
        self.gate.update(status="partial", uncompared_steps=[{"step": "clippy", "reason": "partial"}],
                         existing_findings=[dict(issue("same"), line=n) for n in range(1, 2001)],
                         added_findings=[issue("new")], resolved_findings=[issue("fixed")],
                         unclassified_findings=[issue("unknown")])
        self.metric_comp["existing_findings"] = [issue("metric stock")]
        self.render()
        wiki = self.path / "wiki-input.md"
        report.render(self.path, 1, 5, wiki_path=wiki, expected_base="a" * 40)
        result = wiki.read_text(encoding="utf-8")
        self.assertIn("BotGate · Clippy · 2000 项", result)
        self.assertIn("1998, 1999, 2000", result)
        self.assertIn("BotMetric · 1 项", result)
        for token in ("new", "fixed", "unknown"):
            self.assertNotIn(token, result)
        report.render(self.path, 1, 5, wiki_path=wiki, expected_base="b" * 40)
        self.assertEqual(wiki.read_bytes(), b"")

    def test_wiki_skips_empty_or_unconfirmed_comparisons(self):
        wiki = self.path / "wiki-input.md"
        self.render()
        report.render(self.path, 1, 5, wiki_path=wiki, expected_base="a" * 40)
        self.assertEqual(wiki.read_bytes(), b"")
        self.metric_comp["existing_findings"] = [issue("wrong baseline")]
        self.metric_comp["base_sha"] = "b" * 40
        self.render()
        report.render(self.path, 1, 5, wiki_path=wiki, expected_base="a" * 40)
        self.assertEqual(wiki.read_bytes(), b"")

    def test_separate_action_outputs_use_pinned_target_and_open_only_added(self):
        self.gate["added_findings"] = [issue("new gate finding")]
        self.metric_comp["existing_findings"] = [issue("old metric finding")]
        self.render()
        metric_dir = self.path / "botmetric"
        metric_dir.mkdir()
        for name in ("metric.json", "metric-comparison.json"):
            (self.path / name).rename(metric_dir / name)
        wiki = self.path / "stock.md"

        def render(base):
            return report.render(self.path, 1, 5, wiki_path=wiki, expected_base=base,
                                 metric_directory=metric_dir, expand_added=True)

        markdown = render("a" * 40)
        self.assertIn("<details open>\n<summary>Clippy · 1 条新增问题", markdown)
        self.assertIn("<details>\n<summary>查看存量问题（1 项）", markdown)
        self.assertIn("old metric finding", wiki.read_text(encoding="utf-8"))
        self.assertNotIn("new gate finding", wiki.read_text(encoding="utf-8"))
        stale = render("b" * 40)
        self.assertIn("🔴 未能比较", stale)
        self.assertNotIn("🟢", stale)
        self.assertEqual(wiki.read_bytes(), b"")

    def test_four_combinations_use_only_new_issues_for_color(self):
        for new, stock in ((0, 0), (0, 1), (1, 0), (1, 1)):
            with self.subTest(new=new, stock=stock):
                self.gate["added_findings"] = [issue("new warning")] * new
                self.gate["existing_findings"] = [issue("old warning")] * stock
                self.metric_comp["existing_findings"] = [issue("old metric")] * stock
                table, detail = self.render()
                self.assertIn(f"| Clippy | BotGate | {'🔴' if new else '🟢'} {new} | {stock} | 1s |", table)
                row = next(line for line in table.splitlines() if line.startswith("| BotMetric |"))
                self.assertTrue(row.endswith(f"| 🟢 0 | {stock} | — |"))
                self.assertEqual(table.count("🔴"), int(new))
                self.assertEqual(table.splitlines()[0].split("|")[1].strip(), "Cargo Check")
                self.assertLess(table.index("BotMetric"), table.index("Rustfmt"))
                self.assertNotIn("warning", table)
                self.assertEqual(detail.count("<details>"), new + stock)
                if new:
                    self.assertIn("<summary>Clippy · 1 条新增问题</summary>", detail)
                    self.assertIn("src/lib.rs:42", detail)
                    self.assertIn("new warning", detail)
                if stock:
                    self.assertIn("<summary>查看存量问题（2 项）</summary>", detail)
                    self.assertIn("old warning", detail)
                    self.assertIn("old metric", detail)

    def test_multiple_new_categories_and_resolved_issues_never_spill_into_table(self):
        self.gate["added_findings"] = [issue("undocumented item", "doc-check"), issue("new warning")]
        self.metric_comp["added_findings"] = [{"code": "BM1", "path": "src/helper.rs",
                                             "location": {"start_line": 3}, "message": "new metric"}]
        self.gate["resolved_findings"] = [issue("old fix")]
        self.metric_comp["metric_deltas"] = {"duplication.code_ratio": 0.015}
        table, detail = self.render()
        self.assertEqual(table.count("🔴 1"), 3)
        self.assertIn("文档检查 · 1 条新增问题", detail)
        self.assertIn("BotMetric · 1 条新增问题", detail)
        self.assertIn("src/helper.rs:3", detail)
        self.assertIn("已解决的问题（1 项）", detail)
        self.assertIn("old fix", detail)
        self.assertIn("+1.5 个百分点", detail)
        self.assertIn("当前 15%", detail)
        self.assertNotIn("查看存量", detail)

    def test_partial_step_preserves_proven_counts_without_reporting_zero(self):
        self.gate.update(status="partial", added_findings=[issue("genuinely new")],
                         existing_findings=[issue("confirmed old")],
                         unclassified_findings=[issue("uncertain"), issue("missing target", "baseline-only")],
                         uncompared_steps=[{"step": "clippy", "reason": "partial coverage"},
                                           {"step": "baseline-only", "reason": "no current step"}])
        table, detail = self.render()
        self.assertIn("🔴 已确认 1（部分未比较） | ≥1", table)
        self.assertIn("| baseline-only | BotGate | 🔴 未能比较 | —", table)
        self.assertIn("| Cargo Check | BotGate | 🟢 0 | 0", table)
        for expected in ("genuinely new", "confirmed old", "uncertain", "partial coverage", "missing target"):
            self.assertIn(expected, detail)
        self.assertNotIn("uncertain", table)

    def test_missing_gate_tools_does_not_mask_metric_or_classify_unknowns(self):
        self.raw = {}
        self.gate = {}
        self.metric_comp["added_findings"] = [issue("metric details")]
        table, details = self.render(None, "工具准备失败（退出码 38）。")
        self.assertIn("| BotGate | 静态与规范检查 | 🔴 未能比较 | —", table)
        row = next(line for line in table.splitlines() if line.startswith("| BotMetric |"))
        self.assertIn("| 🔴 1 | 0", row)
        self.assertIn("退出码 38", details)
        self.assertIn("metric details", details)

    def test_unavailable_and_malformed_compared_reports_fail_visible(self):
        self.raw["steps"] = [run_step("clippy", "failed", diagnostics=[issue("current diagnostic")])]
        self.metric["findings"] = [issue("current metric")]
        for broken in ({}, {"status": "unavailable", "reason": "rule change"},
                       dict(comparison(), base_sha="bad"), dict(comparison(), added_findings=[7]),
                       dict(comparison(), status="partial")):
            with self.subTest(broken=broken):
                self.gate = self.metric_comp = broken
                table, details = self.render()
                self.assertEqual(table.count("🔴 未能比较"), 2)
                self.assertNotIn("🟢", table)
                self.assertIn("current diagnostic", details)
                self.assertIn("current metric", details)

    def test_checks_using_different_target_commits_do_not_report_green(self):
        self.metric_comp["base_sha"] = "c" * 40
        table, details = self.render()
        self.assertNotIn("🟢", table)
        self.assertIn("比较基线不一致", details)

    def test_mixed_attempts_show_only_the_last_run_and_keep_skips_neutral(self):
        self.raw["steps"] = [run_step("check", "failed", attempt=1), run_step("check", "passed", attempt=2),
                             run_step("a-custom-task", "skipped")]
        table, detail = self.render()
        self.assertEqual(table.count("| Cargo Check "), 1)
        self.assertIn("⏭ 跳过 | —", table)
        self.assertFalse(detail)

    def test_large_reports_preserve_folds_and_cannot_inject_markup_or_table_cells(self):
        name = "odd|step</summary>\n<details open>"
        self.raw["steps"].append(run_step(name))
        bad = issue("</details>|" + "long message " * 80, name)
        for key in ("added_findings", "existing_findings", "resolved_findings"):
            self.gate[key] = [bad] * 1000
            self.metric_comp[key] = [bad] * 1000
        table, detail = self.render()
        self.assertIn("odd&#124;step&lt;/summary&gt;", table)
        self.assertIn("1000", table)
        self.assertIn("&lt;/details&gt;", detail)
        self.assertIn("完整明细见归档", detail)
        self.assertLess(len(table) + len(detail), 44000)


if __name__ == "__main__":
    unittest.main()
