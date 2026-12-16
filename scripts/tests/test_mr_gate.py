import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
from unittest import mock


spec = importlib.util.spec_from_file_location("mr_gate", Path(__file__).resolve().parents[2] / ".ci/mr_gate.py")
gate = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gate)


class MrGate(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.git("init", "-q")
        self.write("Cargo.toml", '[workspace]\nresolver="2"\nmembers=["lib-a","lib-b","app","other"]\n')
        for name, dependency in (("lib-a", ""), ("lib-b", 'renamed-a={package="lib-a",path="../lib-a"}'),
                                 ("app", 'lib-b={path="../lib-b"}'), ("other", "")):
            self.write(f"{name}/Cargo.toml",
                       f'[package]\nname="{name}"\nversion="0.1.0"\nedition="2021"\n[dependencies]\n{dependency}\n')
            self.write(f"{name}/src/lib.rs", "pub fn original() {}\n")
        self.write(".ci/task.sh", "true\n")
        self.write("lib-a/src/old.rs", "pub struct Old;\n")
        self.git("add", ".")
        self.git("-c", "user.name=CI", "-c", "user.email=ci@example.invalid", "commit", "-qm", "base")

    def write(self, path, content):
        path = self.root / path
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8")

    def git(self, *args):
        subprocess.run(["git", *args], cwd=self.root, capture_output=True, check=True)

    def test_missing_metadata_falls_back_to_workspace(self):
        (self.root / "lib-a/src/lib.rs").unlink()
        self.git("add", "-u")
        (self.root / "Cargo.toml").unlink()
        self.assertEqual(gate.select_packages(self.root)[0], [])

    def test_unstaged_edits_do_not_enter_the_premerge_scope(self):
        self.write("app/src/lib.rs", "pub fn not_part_of_the_pr() {}")
        self.assertEqual(gate.select_packages(self.root), ([], "no staged paths"))

    def test_only_cargo_steps_receive_selected_packages(self):
        out = self.root / "reports"
        for packages in ([], ["app", "lib-a"]):
            with self.subTest(packages=packages), mock.patch.object(gate, "select_packages", return_value=(packages, "test")), \
                    mock.patch.object(gate.sys, "argv", ["mr_gate.py", str(out), "run", "pr"]), \
                    mock.patch.object(gate, "gate_environment", return_value={"PATH": "mr-gate"}) as environment, \
                    mock.patch.object(gate.os, "execvpe") as execute:
                gate.main()
                args = ["bot-gate", "run", "pr", "--step-output-limit", "16777216",
                        "--stream-logs", "never", "--skip", "metric"]
                for name in packages:
                    args.extend(["--package", name])
                environment.assert_called_once_with()
                execute.assert_called_once_with("bot-gate", args, {"PATH": "mr-gate"})
                scope = json.loads((out / "gate-scope.json").read_text())
                self.assertEqual(scope["packages"], packages)
                self.assertEqual(scope["mode"], "packages" if packages else "workspace")

    @unittest.skipUnless(os.name == "posix", "uses the POSIX Cargo adapter deployed on Jenkins")
    def test_mr_cargo_adapter_preserves_arguments_and_exit_code(self):
        self.write("tools/cargo", '#!/bin/sh\nprintf "%s\\n" "$@"\nexit 39\n')
        cargo = self.root / "tools/cargo"
        cargo.chmod(0o755)
        wrapper = Path(gate.__file__).resolve().parent / "mr-cargo-bin"
        # A second invocation with the adapter on PATH must still select real Cargo.
        with mock.patch.dict(os.environ, PATH=os.pathsep.join(map(str, [wrapper, cargo.parent]))):
            env = gate.gate_environment()
        self.assertEqual(Path(env["MR_GATE_REAL_CARGO"]), cargo)
        self.assertEqual(env["PATH"].split(os.pathsep), [str(wrapper), str(cargo.parent)])
        for name in ("check", "clippy", "doc"):
            args = [name, "-p", "example", "--", "lint with spaces", "--keep-going"]
            result = subprocess.run(["cargo", *args], env=env, capture_output=True, text=True)
            self.assertEqual(result.stdout.splitlines(), [name, "--keep-going", *args[1:]])
            self.assertEqual(result.returncode, 39)
        for args in (["check", "--locked", "--keep-going"], ["fmt", "--check"],
                     ["metadata", "--no-deps"], ["install", "bot-gate"], ["build", "--release"]):
            result = subprocess.run(["cargo", *args], env=env, capture_output=True, text=True)
            self.assertEqual(result.stdout.splitlines(), args)
            self.assertEqual(result.returncode, 39)

    def test_removed_manifest_and_mixed_ci_changes_force_full_checks(self):
        self.write("lib-a/src/lib.rs", "pub fn changed() {}")
        self.git("add", "lib-a")
        self.write(".ci/task.sh", "exit 0")
        self.git("add", ".ci/task.sh")
        self.assertEqual(gate.select_packages(self.root)[0], [])
        self.git("reset", "-q", "HEAD", "--", ".ci/task.sh")
        self.git("rm", "-q", "other/Cargo.toml")
        self.assertEqual(gate.select_packages(self.root)[0], [])

    def test_configured_workspace_override_uses_full_gate(self):
        self.write(".cargo/config.toml", 'paths = ["lib-a"]')
        self.write("other/src/lib.rs", "pub fn change() {}")
        self.git("add", "other/src/lib.rs")
        self.assertEqual(gate.select_packages(self.root), ([], "workspace dependency overrides"))

    @unittest.skipUnless(os.name == "posix", "exercises the Jenkins Bash entry point")
    def test_gate_preparation_failure_clears_old_results_and_still_runs_metric(self):
        script = Path(gate.__file__).with_name("botgate.sh")
        out = self.root / ".botgate"
        self.write(".botgate/report.json", "stale")
        self.write("tools/bot-gate-1/bin/bot-gate", '#!/bin/sh\n[ "$1" != config ] || exit 39\n')
        self.write("tools/bot-metric-1/bin/bot-metric", "#!/bin/sh\nexit 0\n")
        for name in ("cargo-fmt", "cargo-clippy"):
            self.write("bin/" + name, "#!/bin/sh\nexit 0\n")
        for folder in ("bin", "tools/bot-metric-1/bin", "tools/bot-gate-1/bin"):
            for tool in (self.root / folder).iterdir():
                tool.chmod(0o755)
        shutil.copyfile(script, self.root / "botgate.sh")
        self.write("mr_metric.py", "from pathlib import Path\nimport sys\nPath(sys.argv[1]).mkdir(exist_ok=True)\n"
                   "(Path(sys.argv[1]) / 'metric.json').write_text('fresh')\n")
        env = dict(os.environ, CI_EVENT="merge_request", CI_TOOLS_CACHE=str(self.root / "tools"),
                   BOT_GATE_VERSION="1", BOT_METRIC_VERSION="1", GATE_OUT_DIR=str(out), GATE_PROFILE="pr",
                   PATH=str(self.root / "bin") + os.pathsep + os.environ["PATH"])
        subprocess.run(["bash", "botgate.sh", str(self.root)], cwd=self.root, env=env, capture_output=True, check=True)
        self.assertFalse((out / "report.json").exists())
        self.assertTrue((self.root / "gate.output-ready").exists())
        self.assertEqual((out / "metric.json").read_text(), "fresh")
        self.assertEqual((self.root / "gate.status").read_text().split()[:2], ["39", "0"])

    @unittest.skipUnless(shutil.which("cargo"), "uses the real offline Cargo dependency graph")
    def test_staged_rename_checks_both_owners_and_transitive_dependents(self):
        subprocess.run(["cargo", "generate-lockfile", "--offline"], cwd=self.root, capture_output=True, check=True)
        self.git("mv", "lib-a/src/old.rs", "other/src/moved.rs")
        self.assertEqual(gate.select_packages(self.root)[0], ["app", "lib-a", "lib-b", "other"])

        self.git("reset", "-q", "HEAD", "--", "other")
        self.assertEqual(gate.select_packages(self.root)[0], ["app", "lib-a", "lib-b"])
        self.git("reset", "--hard", "-q")
        self.write("lib-b/schema.json", "{}")
        self.git("add", "lib-b/schema.json")
        self.assertEqual(gate.select_packages(self.root)[0], ["app", "lib-b"])
        self.write("scripts/shared.py", "pass")
        self.git("add", "scripts/shared.py")
        self.assertEqual(gate.select_packages(self.root)[0], [])


if __name__ == "__main__":
    unittest.main()
