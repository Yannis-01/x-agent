import importlib.util
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch


source = Path(__file__).resolve().parents[2] / ".ci/mr_gate_diff.py"
sys.path.insert(0, str(source.parent))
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

    def test_generated_sdk_compares_real_files_once_across_all_steps(self):
        base = self.root / "pinned"
        generated = Path("clients/agent-client-sdk/rust/src/gen/api.rs")
        for checkout, prefix in [(base, ""), (self.root, "// generated prefix\n")]:
            path = checkout / generated
            path.parent.mkdir(parents=True)
            path.write_text(prefix + self.content)
            path.with_name("stable.rs").write_text(self.content)
        old = diagnostic(generated.as_posix(), 2)
        new = diagnostic(generated.as_posix(), 3)
        stable = diagnostic(generated.with_name("stable.rs").as_posix(), 2)
        steps = ["clippy", "doc-check", "check"]
        with patch.object(diff.subprocess, "run", wraps=subprocess.run) as git:
            report = diff.compare_reports({"steps": [step(new, stable, name=s) for s in steps]},
                                          {"steps": [step(old, stable, name=s) for s in steps]},
                                          self.root, base, self.base)
        self.assertEqual(len(report["existing_findings"]), 6)
        self.assertFalse(report["added_findings"] or report["resolved_findings"])
        commands = [call.args[0] for call in git.call_args_list]
        self.assertEqual(sum("--no-index" in c for c in commands), 1)
        self.assertEqual(sum("ls-files" in c for c in commands), 1)

    def cargo_output(self, slot, relative, content):
        out = self.root / slot / "debug/build/package/hash/out"
        physical = out / relative
        physical.parent.mkdir(parents=True, exist_ok=True)
        physical.write_text(content)
        return {"root": str(out), "path": relative}

    def test_protobuf_out_dir_maps_contents_across_cargo_targets_and_steps(self):
        path = "crates/protocol/$OUT_DIR/generated.rs"
        stable = "crates/protocol/$OUT_DIR/stable.rs"
        old = {path: [self.cargo_output("base-cache", "generated.rs", self.content)],
               stable: [self.cargo_output("base-cache", "stable.rs", self.content)]}
        updated = "// prost generated header\n" + self.content.replace("do_work()", "new_call()")
        new = {path: [self.cargo_output(slot, "generated.rs", updated) for slot in ("pr-cache", "variant")],
               stable: [self.cargo_output("pr-cache", "stable.rs", self.content)]}
        steps = ["check", "clippy", "doc-check"]
        with patch.object(diff.subprocess, "run", wraps=subprocess.run) as git:
            result = self.compare([step(diagnostic(path, 2), diagnostic(path, 3), diagnostic(stable, 2),
                                        name=s, cargoGeneratedFiles=old) for s in steps],
                                  [step(diagnostic(path, 3), diagnostic(path, 4), diagnostic(stable, 2),
                                        name=s, cargoGeneratedFiles=new) for s in steps])
        self.assertEqual(result["status"], "compared")
        self.assertEqual(len(result["existing_findings"]), 6)
        self.assertEqual([r["line"] for r in result["added_findings"]], [4] * 3)
        self.assertEqual([r["line"] for r in result["resolved_findings"]], [3] * 3)
        self.assertEqual(sum("--no-index" in c.args[0] for c in git.call_args_list), 1)
        self.assertNotIn("pr-cache", str(result))
        self.assertNotIn("base-cache", str(result))

    def test_conflicting_cargo_output_variants_only_make_that_files_findings_unknown(self):
        path = "crates/protocol/$OUT_DIR/generated.rs"
        old = self.cargo_output("base-cache", "generated.rs", self.content)
        new = self.cargo_output("variant", "generated.rs", "other generated content")
        rows = [diagnostic(path, 2), diagnostic("src.rs", 2)]
        result = self.compare([step(*rows, cargoGeneratedFiles={path: [old]})],
                              [step(*rows, cargoGeneratedFiles={path: [old, new]})])
        self.assertEqual(result["status"], "partial")
        self.assertEqual([r["path"] for r in result["existing_findings"]], ["src.rs"])
        self.assertEqual([r["path"] for r in result["unclassified_findings"]], [path])
        self.assertFalse(result["added_findings"] or result["resolved_findings"])
        self.assertIn("1 条基线命中", result["uncompared_steps"][0]["reason"])

    def test_out_dir_refuses_non_files_and_links_leading_elsewhere(self):
        record = self.cargo_output("old", "api.rs", self.content)
        root = Path(record["root"])
        (root / "subdir").mkdir()
        with patch.object(diff.filecmp, "cmp") as cmp:
            for invalid in ("subdir", "../src.rs"):
                self.assertIsNone(diff.cargo_source([(str(root), invalid)]))
            try:
                (root / "linked.rs").symlink_to(self.root / "src.rs")
            except OSError:
                pass  # Windows can require a privilege for creating symlinks.
            else:
                self.assertIsNone(diff.cargo_source([(str(root), "linked.rs")]))
            cmp.assert_not_called()

    def test_reindent_projects_column_and_keeps_new_site_distinct(self):
        (self.root / "src.rs").write_text(self.content.replace("    let unused", "        let unused"))
        self.git("add", "src.rs")
        old = {**diagnostic(), "column": 9}
        same = {**diagnostic(), "column": 13}
        other = {**diagnostic(), "column": 17}
        report = self.compare([step(old)], [step(other, same)])
        self.assertEqual([r["column"] for r in report["existing_findings"]], [13])
        self.assertEqual([r["column"] for r in report["added_findings"]], [17])
        self.assertFalse(report["resolved_findings"])

    def test_replaced_statement_with_same_location_rule_and_message_is_new(self):
        (self.root / "src.rs").write_text(self.content.replace("let unused = 1", "let unused = 2"))
        self.git("add", "src.rs")
        item = {**diagnostic(), "column": 9}
        report = self.compare([step(item)], [step(item)])
        self.assertFalse(report["existing_findings"])
        self.assertEqual(len(report["added_findings"]), 1)
        self.assertEqual(len(report["resolved_findings"]), 1)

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

    def test_checkout_prefix_does_not_corrupt_workspace_directory_in_paths_messages_or_commands(self):
        path = "crates/core/contracts/core-openapi/src/v1/workspace/mod.rs"

        def run(root, source):
            message = f"see `{root}/{path}` and {path}; external /opt/workspace/tool.rs"
            command = f'cd "{root}" && cargo check --manifest-path={root}/{path} --file {path}'
            return step(diagnostic(source, message=message), command=command)

        for source in [path, "/workspace/" + path]:
            with self.subTest(source=source):
                report = self.compare([run("/tmp/old-base", "/tmp/old-base/" + path)],
                                      [run("/workspace", source)])
                self.assertEqual(report["status"], "compared")
                self.assertEqual(len(report["existing_findings"]), 1)
                row = report["existing_findings"][0]
                self.assertEqual(row["path"], path)
                self.assertEqual(row["message"], f"see `{path}` and {path}; external /opt/workspace/tool.rs")
                self.assertFalse(report["added_findings"] or report["resolved_findings"])

        # Distinct real modules must not collapse to the same identity.
        other = path.replace("v1/workspace/", "v1")
        report = self.compare([step(diagnostic(other))], [step(diagnostic(path))])
        self.assertEqual([r["path"] for r in report["added_findings"]], [path])
        self.assertEqual([r["path"] for r in report["resolved_findings"]], [other])

    def test_no_comparable_steps_does_not_report_zero_new(self):
        reports = self.compare([step(status="skipped")], [step(status="skipped")])
        self.assertEqual(reports["status"], "unavailable")
        reports = self.compare([step(status="timed-out")], [step(diagnostic())])
        self.assertEqual(reports["status"], "unavailable")
        self.assertEqual(len(reports["unclassified_findings"]), 1)

    def test_verified_workspace_doc_expansion_compares_new_crates_without_weakening_flags(self):
        canonical = ["cargo", "doc", "--no-deps", "--locked", "--workspace"]
        old = step(diagnostic(message="existing docs"), name="doc-check", command="cargo doc -p app",
                   cargoWorkspaceCommand=canonical, cargoCoverage={"success": True})
        new = step(diagnostic(message="existing docs"), diagnostic(message="new docs", path="new.rs"),
                   name="doc-check", command="cargo doc -p app -p kernel",
                   cargoWorkspaceCommand=canonical, cargoCoverage={"success": True})
        result = self.compare([old], [new])
        self.assertEqual(result["status"], "compared")
        self.assertEqual([r["message"] for r in result["existing_findings"]], ["existing docs"])
        self.assertEqual([r["message"] for r in result["added_findings"]], ["new docs"])
        new["cargoWorkspaceCommand"] = [*canonical, "--all-features"]
        self.assertEqual(self.compare([old], [new])["status"], "unavailable")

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

    def test_failed_cargo_runs_only_assert_absence_for_completed_units(self):
        def unit(target, message):
            return {**diagnostic(message=message), "cargoTargets": [target]}

        coverage = {"success": False, "completedTargets": ["ok"], "observedTargets": ["broken", "ok"]}
        shared = unit("broken", "on both sides")
        before = step(shared, unit("ok", "resolved"), unit("broken", "missing on current"),
                      status="failed", failureClass="code-failure", cargoCoverage=coverage)
        now = step(shared, unit("ok", "new"), unit("broken", "missing on base"),
                   status="failed", failureClass="code-failure", cargoCoverage=coverage)
        report = self.compare([before], [now])
        self.assertEqual(report["status"], "partial")
        for group, msg in [("existing", "on both sides"), ("added", "new"),
                           ("resolved", "resolved"), ("unclassified", "missing on base")]:
            self.assertEqual([r["message"] for r in report[group + "_findings"]], [msg])
            self.assertNotIn("cargoTargets", report[group + "_findings"][0])
        self.assertIn("1 条基线命中", report["uncompared_steps"][0]["reason"])

        # Failure does not invalidate positive evidence or a clean opposite run.
        base_success = step(cargoCoverage={"success": True, "completedTargets": [], "observedTargets": []})
        result = self.compare([base_success], [step(unit("new-crate", "observed"), cargoCoverage=coverage)])
        self.assertEqual(result["status"], "compared")
        self.assertEqual([r["message"] for r in result["added_findings"]], ["observed"])
        matched = self.compare([step(shared, cargoCoverage=coverage)], [step(shared, cargoCoverage=coverage)])
        self.assertEqual(matched["status"], "compared")


if __name__ == "__main__":
    unittest.main()
