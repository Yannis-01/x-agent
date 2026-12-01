import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import unittest


ROOT = Path(__file__).resolve().parents[2]
TOOLS = Path(__file__).parent / "fixtures/ci_parallel_tools.sh"


@unittest.skipUnless(sys.platform.startswith("linux"), "Jenkins builds run in a Linux sandbox")
class CiBuildParallel(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        shutil.copytree(ROOT / ".ci", self.root / ".ci")
        (self.root / "Cargo.toml").write_text('cordis-rs = { git = "https://example.invalid/cordis" }\n')
        scripts = self.root / "scripts"
        scripts.mkdir()
        for name in ("check_ssot_layout", "generate_core_plugin_catalog", "check_plugin_boundaries", "check_test_layout"):
            (scripts / f"{name}.py").touch()
        self.bin = self.root / "bin"
        self.bin.mkdir()
        tool = self.root / "stub.sh"
        shutil.copyfile(TOOLS, tool)
        tool.chmod(0o755)
        for name in ("git", "cargo", "rustc", "cargo-fmt", "cargo-clippy", "cargo-zigbuild", "cargo-xwin",
                     "runWithLog", "saveDist", "saveLogs", "saveReport"):
            (self.bin / name).symlink_to(tool)
        for name, version in (("bot-gate", "1.4.2"), ("bot-metric", "1.4.0")):
            path = self.root / "tools" / f"{name}-{version}" / "bin" / name
            path.parent.mkdir(parents=True)
            path.symlink_to(tool)

    def start(self):
        env = dict(HOME=str(self.root), PATH=f"{self.bin}:/usr/bin:/bin", CI="true",
                   CI_TOOLS_CACHE=str(self.root / "tools"), STATE=str(self.root))
        self.log = self.root / "console.log"
        with self.log.open("wb") as log:
            self.job = subprocess.Popen(["bash", ".ci/build.sh"], cwd=self.root, env=env,
                                        stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
        self.addCleanup(self.stop_job)

    def stop_job(self):
        # Release the doubles even if an assertion aborts a partially started build.
        for phase in ("build", "gate"):
            self.release(phase)
        if self.job.poll() is None:
            self.job.terminate()
            try:
                self.job.wait(timeout=5)
            except subprocess.TimeoutExpired:
                os.killpg(self.job.pid, signal.SIGKILL)
                self.job.wait(timeout=5)

    def release(self, phase):
        (self.root / f"{phase}.release").touch()

    def wait_for_branches(self):
        # Neither mock can finish before the test explicitly releases it.
        pids = [self.root / f"{name}.pid" for name in ("build", "gate")]
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline and self.job.poll() is None:
            if all(path.is_file() and path.stat().st_size for path in pids):
                return [int(path.read_text()) for path in pids]
            time.sleep(0.02)
        self.fail("branches did not overlap:\n" + self.log.read_text())

    def assert_stopped(self, pid):
        # An exited orphan can remain a zombie briefly until the system reaps it.
        stat = Path(f"/proc/{pid}/stat")
        try:
            self.assertEqual(stat.read_text().split(") ", 1)[1][0], "Z", f"child {pid} is still running")
        except FileNotFoundError:
            pass

    def test_nonblocking_gate_failure_still_publishes_report_and_all_platforms(self):
        (self.root / "gate.fail").touch()
        self.start()
        self.wait_for_branches()
        self.release("gate")
        self.release("build")
        self.assertEqual(self.job.wait(timeout=10), 0, self.log.read_text())
        self.assertIn("CI_REPORT_V2", (self.root / "report").read_text())
        self.assertIn("17", (self.root / "report").read_text())
        self.assertIn("fixture BotGate diagnostics", (self.root / "botgate-console.log").read_text())
        self.assertEqual(len((self.root / "dist").read_text().splitlines()), 15)

    def test_build_failure_preserves_exit_code_and_stops_gate_descendants(self):
        (self.root / "build.fail").touch()
        self.start()
        _, gate_child = self.wait_for_branches()
        self.release("build")
        self.assertEqual(self.job.wait(timeout=10), 47, self.log.read_text())
        self.assert_stopped(gate_child)
        self.assertFalse((self.root / "dist").exists())

    def test_cancel_parent_reaps_both_branches(self):
        self.start()
        children = self.wait_for_branches()
        self.job.terminate()
        self.assertIn(self.job.wait(timeout=10), (143, -signal.SIGTERM), self.log.read_text())
        for child in children:
            self.assert_stopped(child)

    def test_failed_preflight_starts_neither_branch(self):
        (self.root / "scripts/check_plugin_boundaries.py").write_text("raise SystemExit(37)\n")
        self.start()
        self.assertEqual(self.job.wait(timeout=10), 37, self.log.read_text())
        self.assertFalse(any(self.root.glob("*.pid")))
