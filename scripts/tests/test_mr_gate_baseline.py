import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest import mock


sys.path.insert(0, str(Path(__file__).resolve().parents[2] / ".ci"))
import mr_gate
import mr_gate_baseline as runner
sys.path.pop(0)


class MrGateBaseline(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve() / "repo"
        self.root.mkdir()
        self.git("init", "-q")
        self.git("config", "user.name", "test")
        self.git("config", "user.email", "test@example.invalid")
        (self.root / "bot-gate.toml").write_text('profile="pr"\n')
        (self.root / "tracked").write_text("old master")
        self.git("add", ".")
        self.git("commit", "-qm", "base")
        self.sha = self.git("rev-parse", "HEAD")
        (self.root / "tracked").write_text("unrelated newer master")
        self.git("commit", "-qam", "other merge")
        self.git("update-ref", "refs/remotes/origin/master", self.git("rev-parse", "HEAD"))
        self.git("checkout", "-q", "--detach", self.sha)
        (self.root / "tracked").write_text("PR merged into the index")
        self.git("add", "tracked")
        self.out = self.root / ".botgate"
        self.out.mkdir()
        (self.out / "gate-scope.json").write_text(json.dumps({"mode": "packages", "packages": ["lib", "cli"]}))
        (self.out / "report.json").write_text('{"steps":[]}')

    def git(self, *args):
        return subprocess.check_output(["git", *args], cwd=self.root, text=True).strip()

    def test_metric_and_gate_read_same_pinned_checkout_and_gate_uses_selected_packages(self):
        observed = {}
        real_run = subprocess.run

        def metric(root, out, prepared_base):
            observed["base"] = prepared_base(self.sha)
            self.assertEqual((observed["base"] / "tracked").read_text(), "old master")
            return 0

        def invoke(args, **options):
            if args[0] != "bot-gate":
                return real_run(args, **options)
            self.assertEqual(options["cwd"], observed["base"])
            self.assertEqual(options["env"]["PATH"], "same MR cargo wrapper")
            self.assertEqual(args[-6:], ["--skip", "metric", "--package", "lib", "--package", "cli"])
            target = (self.root / (os.environ.get("CARGO_TARGET_DIR") or "target")).resolve()
            self.assertEqual(Path(options["env"]["CARGO_TARGET_DIR"]), target / "mr-gate-baseline")
            report_dir = Path(args[args.index("--out-dir") + 1])
            report_dir.mkdir()
            (report_dir / "report.json").write_text('{"steps":[]}')
            return subprocess.CompletedProcess(args, 1)

        with (mock.patch.object(runner.mr_metric, "run", side_effect=metric),
              mock.patch.object(runner.mr_gate, "gate_environment", return_value={"PATH": "same MR cargo wrapper"}),
              mock.patch.object(runner.subprocess, "run", side_effect=invoke),
              mock.patch.object(runner, "enrich_reports") as enrich,
              mock.patch.object(runner, "compare_reports", return_value={"status": "compared"}) as diff):
            self.assertEqual(runner.run(self.root, self.out, "pr", 1, True)["status"], "compared")
        enrich.assert_called_once()
        self.assertEqual(diff.call_args.args[-3:], (self.root, observed["base"], self.sha))
        self.assertFalse(observed["base"].exists())
        self.assertEqual(self.git("diff", "--cached", "--name-only"), "tracked")

    def test_changed_lint_policy_does_not_turn_findings_into_new_or_stock(self):
        (self.root / "bot-gate.toml").write_text('profile="deep"\n')
        self.git("add", "bot-gate.toml")
        result = runner.run(self.root, self.out, "pr", 0, False)
        self.assertEqual(result["status"], "unavailable")
        self.assertEqual(result["base_sha"], self.sha)
        self.assertIn("配置", result["reason"])
        self.assertNotIn("added_findings", result)

    def test_invalid_current_report_records_an_unavailable_comparison(self):
        (self.out / "report.json").write_text('[{"status":"ok"}]')
        result = runner.run(self.root, self.out, "pr", 0, False)
        self.assertEqual(result["status"], "unavailable")
        self.assertIn("报告格式异常", result["reason"])
        self.assertEqual(json.loads((self.out / "gate-comparison.json").read_text(encoding="utf-8")), result)

    def test_checkout_failure_is_recorded_and_does_not_discard_current_metric(self):
        def metric(root, out, prepared_base):
            (out / "metric.json").write_text('{"current":true}')
            with self.assertRaises(ValueError):
                prepared_base(self.sha)
        with (mock.patch.object(runner.mr_metric, "checkout_base", side_effect=ValueError("generation failed")) as checkout,
              mock.patch.object(runner.mr_metric, "run", side_effect=metric)):
            result = runner.run(self.root, self.out, "pr", 1, True)
        self.assertEqual(result["reason"], "generation failed")
        self.assertEqual(result["base_sha"], self.sha)
        checkout.assert_called_once()
        self.assertEqual(json.loads((self.out / "metric.json").read_text()), {"current": True})

    def test_new_and_renamed_package_identities_select_workspace_on_both_sides(self):
        self.git("restore", "--staged", "tracked")
        package = self.root / "member"
        package.mkdir()
        manifest = package / "Cargo.toml"
        manifest.write_text('[package]\nname="old"\n')
        self.git("add", "member")
        self.assertIn("package added", mr_gate.select_packages(self.root)[1])
        self.git("commit", "-qm", "add package")
        manifest.write_text('[package]\nname="new"\n')
        self.git("add", "member")
        self.assertIn("package renamed", mr_gate.select_packages(self.root)[1])


if __name__ == "__main__":
    unittest.main()
