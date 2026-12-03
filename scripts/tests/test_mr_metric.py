import importlib.util
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
from unittest.mock import patch


spec = importlib.util.spec_from_file_location("mr_metric", Path(__file__).resolve().parents[2] / ".ci/mr_metric.py")
metric = importlib.util.module_from_spec(spec)
spec.loader.exec_module(metric)


class MrMetric(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name) / "repo"
        self.root.mkdir()
        self.git("init", "--quiet")
        self.git("config", "user.name", "test")
        self.git("config", "user.email", "test@example.invalid")

    def git(self, *args):
        return subprocess.check_output(["git", *args], cwd=self.root, text=True).strip()

    def commit(self, message):
        self.git("add", ".")
        self.git("commit", "--quiet", "-m", message)
        return self.git("rev-parse", "HEAD")

    def test_checkout_uses_pinned_object_and_generates_sdk_from_base(self):
        scripts = self.root / "scripts"
        scripts.mkdir()
        (self.root / "version").write_text("old")
        (scripts / "export_openapi.py").write_text(
            "from pathlib import Path\nPath('api').write_text(Path('version').read_text())\n")
        (scripts / "generate_rust_sdk.py").write_text(
            "from pathlib import Path\nPath('sdk').write_text(Path('api').read_text())\n")
        pinned = self.commit("old master")
        (self.root / "version").write_text("new")
        latest = self.commit("later master")
        self.git("update-ref", "refs/remotes/origin/master", latest)
        self.git("checkout", "--quiet", "--detach", pinned)
        (self.root / "version").write_text("merged")
        self.git("add", "version")
        base = self.root.parent / "baseline"
        metric.checkout_base(self.root, base, pinned)
        self.assertEqual((base / "sdk").read_text(), "old")
        self.assertEqual((self.root / "version").read_text(), "merged")
        self.assertEqual(self.git("diff", "--cached", "--name-only"), "version")

    def test_unavailable_comparison_preserves_check_result_without_classifying_findings(self):
        (self.root / "file").touch()
        pinned = self.commit("base")
        with patch.object(metric, "check_report", return_value=({"findings": []}, 1)), \
                patch.object(metric, "compare", side_effect=ValueError("incompatible configuration")):
            self.assertEqual(metric.run(self.root, self.root / "out"), 1)
        self.assertEqual(metric.read_json(self.root / "out/metric-comparison.json"),
                         {"status": "unavailable", "base_sha": pinned, "reason": "incompatible configuration"})

    def test_two_packages_with_same_subject_are_distinguished_by_native_path(self):
        keys, findings, packages = set(), [], []
        for package in ("client", "server"):
            path = self.root / package
            packages.append({"name": package, "manifest_path": str(path / "Cargo.toml")})
            findings.append({"rule_id": "file", "stable_subject": "file", "location_kind": "file",
                             "path": str(path / "src/lib.rs")})
            keys.add(json.dumps({"rule": "file", "subject": "file", "location_kind": "file", "owners": [],
                                 "package": package, "path": "src/lib.rs", "related_locations": []}))
        report = {"input": {"packages": packages}, "findings": findings}
        by_key = metric.match_findings(report, keys, self.root)
        for key in keys:
            self.assertEqual(by_key[key]["path"], json.loads(key)["package"] + "/src/lib.rs")
        with self.assertRaises(ValueError):
            metric.match_findings(report, set(), self.root)

    @unittest.skipUnless(shutil.which("bot-metric") and shutil.which("cargo"), "requires installed BotMetric and Cargo")
    def test_native_whole_workspace_comparison_uses_staged_pr_input(self):
        (self.root / "Cargo.toml").write_text('[workspace]\nmembers=["left","right"]\nresolver="2"\n')
        (self.root / "bot-metric.toml").write_text('[thresholds]\nhuge_function_lines=2\n')
        for crate in ("left", "right"):
            directory = self.root / crate
            (directory / "src").mkdir(parents=True)
            (directory / "Cargo.toml").write_text(f'[package]\nname="{crate}"\nversion="0.1.0"\nedition="2021"\n')
            (directory / "src/lib.rs").write_text(f"pub fn {crate}() {{\n    let _a=1;\n    let _b=2;\n}}\n")
        sha = self.commit("base")
        path = self.root / "left/src/lib.rs"
        path.write_text(path.read_text().replace("fn left()", "fn added()") + "pub fn small() {}\n")
        self.git("add", "left/src/lib.rs")
        out = self.root.parent / "out"
        metric.run(self.root, out)
        result = metric.read_json(out / "metric-comparison.json")
        self.assertEqual(result["status"], "compared", result)
        self.assertEqual(result["base_sha"], sha)
        self.assertGreater(result["metric_deltas"]["size.nbnc_lines"], 0)
        for group, crate in [("added_findings", "left"), ("existing_findings", "right"), ("resolved_findings", "left")]:
            self.assertIn(crate + "/src/lib.rs", [f["path"] for f in result[group] if f.get("code") == "BM001"])


if __name__ == "__main__":
    unittest.main()
