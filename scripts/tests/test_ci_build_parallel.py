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
BRANCHES = ("linux-x86_64", "linux-arm64", "windows-x86_64", "gate")


@unittest.skipUnless(os.name == "posix", "Jenkins publishes on Unix")
class ReleasePublish(unittest.TestCase):
    def test_concurrent_publish_and_failed_replacement_keep_a_complete_flat_release(self):
        script = ROOT / ".ci/publish_release.py"
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            dest = root / "dist" / "linux-arm64"
            dest.parent.mkdir()
            names = ("codeagent", "codeagent-plugin-pack", "codeagent-launcher", "codeagent-updater")
            writers = []
            for version in range(12):
                staging = root / str(version)
                product = staging / "product"
                product.mkdir(parents=True)
                for name in names:
                    (product / name).write_text(str(version))
                writers.append(subprocess.Popen([sys.executable, script, staging, dest]))
            self.assertEqual([p.wait(timeout=15) for p in writers], [0] * len(writers))
            self.assertEqual({p.name for p in dest.iterdir()}, set(names))
            versions = {(dest / name).read_text() for name in names}
            self.assertEqual(len(versions), 1)
            # Each displaced release was a whole directory in the next publisher's backup.
            self.assertEqual(versions | {(p / names[0]).read_text() for p in root.glob("*/previous")},
                             {str(v) for v in range(len(writers))})
            failed = root / "failed"
            failed.mkdir()
            result = subprocess.run([sys.executable, script, failed, dest], capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertFalse((failed / "previous").exists())
            self.assertEqual({(dest / name).read_text() for name in names}, versions)


@unittest.skipUnless(sys.platform.startswith("linux"), "Jenkins builds run in a Linux sandbox")
class CiBuildParallel(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        shutil.copytree(ROOT / ".ci", self.root / ".ci")
        (self.root / ".ci/build-typescript-sdk.sh").write_text("exit 0\n")
        (self.root / ".ci/build-python-sdk.sh").write_text(
            'mkdir -p "$1" && echo current > "$1/codeagent3.whl"\n'
        )
        (self.root / "Cargo.toml").write_text('cordis-rs = { git = "https://example.invalid/cordis" }\n')
        scripts = self.root / "scripts"
        scripts.mkdir()
        for name in ("check_ssot_layout", "generate_core_plugin_catalog", "check_plugin_boundaries",
                     "check_test_layout", "export_openapi", "generate_rust_sdk"):
            (scripts / f"{name}.py").touch()
        (scripts / "package_rust_sdks.py").write_text(
            "import subprocess, sys\nfrom pathlib import Path\nout = Path(sys.argv[-1])\nout.mkdir()\n"
            "for name in ('codeagent-sdk', 'codeagent-sdk-full'):\n    (out / (name + '-0.1.0.crate')).touch()\n"
            "if '--save-dist' in sys.argv: sys.exit(subprocess.call(['saveDist', *sorted(out.glob('*.crate'))]))\n"
        )
        self.bin = self.root / "bin"
        self.bin.mkdir()
        formatter = self.bin / "rustfmt"
        formatter.write_text("#!/bin/sh\nexec cat\n")
        formatter.chmod(0o755)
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

    def start(self, **settings):
        env = dict(HOME=str(self.root), PATH=f"{self.bin}:/usr/bin:/bin", CI="true",
                   CI_TOOLS_CACHE=str(self.root / "tools"), STATE=str(self.root), CARGO_BUILD_JOBS="4")
        env.update(settings)
        self.log = self.root / "console.log"
        with self.log.open("wb") as log:
            self.job = subprocess.Popen(["bash", ".ci/build.sh"], cwd=self.root, env=env,
                                        stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
        self.addCleanup(self.stop_job)

    def stop_job(self):
        # Release the doubles even if an assertion aborts a partially started build.
        for phase in BRANCHES:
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

    def wait_for_branches(self, branches=BRANCHES):
        # No worker can finish before the test explicitly releases it.
        pids = [self.root / f"{name}.pid" for name in branches]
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

    def assert_release_artifacts(self, platforms=BRANCHES[:-1]):
        binaries = ("codeagent", "codeagent-plugin-pack", "codeagent-updater", "codeagent-launcher")
        for platform in platforms:
            built = (self.root / f"{platform}.binaries").read_text().splitlines()
            self.assertCountEqual(built, binaries)
        expected = [f"{platform}/{binary}{'.exe' if platform == 'windows-x86_64' else ''}"
                    for platform in platforms for binary in binaries]
        paths = [Path(line) for line in (self.root / "dist").read_text().splitlines()]
        self.assertCountEqual([f"{path.parent.name}/{path.name}" for path in paths], expected)
        self.assertEqual((self.root / "saveDist.calls").read_text().splitlines(), ["saved"])

    def test_mr_saves_only_windows_while_gate_is_running(self):
        (self.bin / "cargo-zigbuild").unlink()
        (self.root / "gate.fail").touch()
        self.start(CI_EVENT="merge_request")
        self.wait_for_branches(("windows-x86_64", "gate"))
        self.release("windows-x86_64")
        self.wait_for_saved_releases()
        self.assert_release_artifacts(("windows-x86_64",))
        self.assertIsNone(self.job.poll())

        self.release("gate")
        self.assertEqual(self.job.wait(timeout=10), 0, self.log.read_text())
        self.assertIn("17", (self.root / "report").read_text())
        self.assert_release_artifacts(("windows-x86_64",))
        self.assertFalse(any(self.root.glob("linux-*.pid")))
        self.assertEqual((self.root / "saved-wheel").read_text(), "current\n")

    def test_typescript_failure_still_publishes_core_and_reports_gate(self):
        self.assert_sdk_failure_preserves_core("typescript")

    def test_python_failure_still_publishes_core_and_reports_gate(self):
        self.assert_sdk_failure_preserves_core("python")

        self.assertFalse((self.root / "saved-wheel").exists())

    def test_python_archive_failure_still_publishes_core_and_reports_gate(self):
        (self.root / "wheel-save.fail").touch()
        self.release("windows-x86_64")
        self.release("gate")
        self.start(CI_EVENT="merge_request")
        self.assertEqual(self.job.wait(timeout=10), 61, self.log.read_text())
        self.assert_release_artifacts(("windows-x86_64",))
        self.assertIn("CI_REPORT_V2", (self.root / "report").read_text())

    def assert_sdk_failure_preserves_core(self, sdk):
        (self.root / f".ci/build-{sdk}-sdk.sh").write_text("exit 37\n")
        self.release("windows-x86_64")
        self.release("gate")
        self.start(CI_EVENT="merge_request")
        self.assertEqual(self.job.wait(timeout=10), 37, self.log.read_text())
        self.assert_release_artifacts(("windows-x86_64",))
        self.assertIn("CI_REPORT_V2", (self.root / "report").read_text())

    def test_mr_windows_failure_stops_gate(self):
        (self.root / "windows-x86_64.fail").touch()
        self.start(CI_EVENT="merge_request")
        children = self.wait_for_branches(("windows-x86_64", "gate"))
        self.release("windows-x86_64")
        self.assertEqual(self.job.wait(timeout=10), 47, self.log.read_text())
        for child in children:
            self.assert_stopped(child)
        self.assertFalse((self.root / "dist").exists())

    def test_mr_report_render_failure_keeps_artifacts_and_publishes_a_red_row(self):
        (self.root / ".ci/mr_report.py").write_text("raise ValueError('unreadable report')")
        self.release("windows-x86_64")
        self.release("gate")
        self.start(CI_EVENT="merge_request")
        self.assertEqual(self.job.wait(timeout=10), 0, self.log.read_text())
        self.assert_release_artifacts(("windows-x86_64",))
        body = (self.root / "report").read_text()
        self.assertIn("review_table=1", body.splitlines()[0])
        self.assertIn("| 🔴 未能比较 | — | — |", body.splitlines()[2])
        self.assertIn("</details>", body)

    def test_single_compiler_slot_stages_releases_before_gate(self):
        for platform in BRANCHES[:-1]:
            self.release(platform)
        self.start(CI_EVENT="tag_push", CARGO_BUILD_JOBS="1")

        gate = self.root / "gate.pid"
        deadline = time.monotonic() + 8
        while not gate.exists() and self.job.poll() is None and time.monotonic() < deadline:
            time.sleep(0.02)
        self.assertTrue(gate.exists(), self.log.read_text())
        self.assert_release_artifacts()
        self.assertIsNone(self.job.poll())

        self.release("gate")
        self.assertEqual(self.job.wait(timeout=10), 0, self.log.read_text())
        self.assert_release_artifacts()

    def wait_for_saved_releases(self):
        calls = self.root / "saveDist.calls"
        deadline = time.monotonic() + 5
        while not calls.exists() or not calls.stat().st_size:
            if self.job.poll() is not None or time.monotonic() >= deadline:
                self.fail("releases were not saved while BotGate was blocked:\n" + self.log.read_text())
            time.sleep(0.02)

    def test_releases_are_saved_while_gate_is_still_running(self):
        self.start(CI_EVENT="push")
        self.wait_for_branches()
        for name in BRANCHES[:-1]:
            self.release(name)
        self.wait_for_saved_releases()
        self.assert_release_artifacts()
        self.assertIsNone(self.job.poll())
        self.assertFalse((self.root / "report").exists())
        self.release("gate")
        self.assertEqual(self.job.wait(timeout=10), 0, self.log.read_text())
        self.assertIn("CI_REPORT_V2", (self.root / "report").read_text())
        self.assert_release_artifacts()

    def test_save_failure_stops_blocked_gate_and_fails_build(self):
        (self.root / "saveDist.fail").touch()
        self.start()
        children = self.wait_for_branches()
        for name in BRANCHES[:-1]:
            self.release(name)
        self.assertEqual(self.job.wait(timeout=8), 53, self.log.read_text())
        for child in children:
            self.assert_stopped(child)
        self.assertFalse((self.root / "dist").exists())

    def test_nonblocking_gate_failure_still_publishes_report_and_all_platforms(self):
        (self.root / "gate.fail").touch()
        self.start()
        self.wait_for_branches()
        flags = [(self.root / f"{name}.flags").read_text().strip() for name in BRANCHES]
        self.assertEqual(len(set(flags)), 1)
        fifo = Path(flags[0].split("--jobserver-auth=fifo:", 1)[1])
        self.assertTrue(fifo.is_fifo())
        targets = [(self.root / f"{name}.target").read_text().strip() for name in BRANCHES]
        self.assertEqual(len(set(targets)), 4)
        token_fd = os.open(fifo, os.O_RDONLY | os.O_NONBLOCK)
        self.addCleanup(os.close, token_fd)
        with self.assertRaises(BlockingIOError):
            os.read(token_fd, 1)
        self.release("gate")
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            try:
                self.assertEqual(os.read(token_fd, 1), b"+")
                break
            except BlockingIOError:
                time.sleep(0.02)
        else:
            self.fail("completed gate did not return its compiler slot")
        # Return the borrowed slot, just like a Cargo jobserver client.
        with fifo.open("ab", buffering=0) as writer:
            writer.write(b"+")
        for name in BRANCHES[:-1]:
            self.release(name)
        self.assertEqual(self.job.wait(timeout=10), 0, self.log.read_text())
        self.assertIn("CI_REPORT_V2", (self.root / "report").read_text())
        self.assertIn("17", (self.root / "report").read_text())
        self.assertIn("fixture BotGate diagnostics", (self.root / "botgate-console.log").read_text())
        self.assert_release_artifacts()

    def test_build_failure_preserves_exit_code_and_stops_other_branches(self):
        (self.root / "windows-x86_64.fail").touch()
        self.start()
        children = self.wait_for_branches()
        self.release("windows-x86_64")
        self.assertEqual(self.job.wait(timeout=10), 47, self.log.read_text())
        for child in children:
            self.assert_stopped(child)
        self.assertFalse((self.root / "dist").exists())

    def test_cancel_parent_reaps_all_four_branches(self):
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

    def install_catalog_generator(self, inventory):
        script = Path("scripts/generate_core_plugin_catalog.py")
        shutil.copyfile(ROOT / script, self.root / script)
        contracts = self.root / "contracts"
        contracts.mkdir()
        (contracts / "core-plugins.json").write_text(inventory)

    def test_stale_catalog_preflight_reports_repair_without_changing_output(self):
        self.install_catalog_generator('{"plugins": []}')
        relative = Path("crates/core/contracts/core-plugin-catalog/src/lib.rs")
        target = self.root / relative
        target.parent.mkdir(parents=True)
        for original in (None, b"// old catalog\n"):
            with self.subTest(original=original):
                if original is not None:
                    target.write_bytes(original)
                self.start()
                self.assertNotEqual(self.job.wait(timeout=10), 0)
                log = self.log.read_text()
                lines = [line.strip() for line in log.splitlines()]
                command = "python3 scripts/generate_core_plugin_catalog.py"
                self.assertLess(lines.index(command), lines.index(command + " --check"))
                self.assertIn(relative.as_posix(), log)
                self.assertEqual(target.read_bytes() if target.exists() else None, original)
                self.assertFalse(any(self.root.glob("*.pid")))

    def test_invalid_catalog_inventory_keeps_parse_error_without_repair_hint(self):
        self.install_catalog_generator("{")
        self.start()
        self.assertNotEqual(self.job.wait(timeout=10), 0)
        log = self.log.read_text()
        self.assertIn("JSONDecodeError", log)
        self.assertNotIn("python3 scripts/generate_core_plugin_catalog.py", log)
        self.assertFalse(any(self.root.glob("*.pid")))

    def test_gate_output_overlapping_cargo_target_starts_no_workers(self):
        target = self.root / "cache" / "cargo"
        target.mkdir(parents=True)
        platform = self.root / "platform-volume"
        platform.mkdir()
        (target / "linux-x86_64").symlink_to(platform)
        (self.root / "cache-alias").symlink_to(target)
        marker = platform / "keep"
        marker.touch()
        for phase in BRANCHES:
            self.release(phase)
        for output in ("cache/cargo", "cache", "cache/cargo/arm-output",
                       "cache-alias/reports", str(platform)):
            with self.subTest(output=output):
                self.start(CI_EVENT="merge_request", CARGO_TARGET_DIR=str(target), BOT_GATE_OUT_DIR=output)
                self.assertEqual(self.job.wait(timeout=10), 2, self.log.read_text())
                self.assertIn("overlaps Cargo target", self.log.read_text())
                self.assertFalse(any(self.root.glob("*.pid")))
                self.assertTrue(marker.exists())

    def test_gate_output_beside_cargo_target_still_builds(self):
        volume = self.root / "volume"
        volume.mkdir()
        (self.root / "cache").symlink_to(volume)
        self.start(CARGO_TARGET_DIR="cache/cargo", BOT_GATE_OUT_DIR="cache/cargo-reports")
        self.wait_for_branches()
        for phase in BRANCHES:
            self.release(phase)
        self.assertEqual(self.job.wait(timeout=10), 0, self.log.read_text())
        self.assertTrue((self.root / "dist").exists())

    def test_gate_cleanup_preserves_cache_symlink_entries(self):
        gate = self.root / "gate"
        cache = self.root / "cargo-volume"
        gate.mkdir()
        cache.mkdir()
        (gate / "cargo-link").symlink_to(cache)
        (self.root / "cargo-alias").symlink_to("gate/cargo-link")
        (cache / "report-link").symlink_to(gate)
        for phase in BRANCHES:
            self.release(phase)
        for target, output in (("gate/cargo-link", "gate"),
                               ("cargo-alias/subdir", "gate"),
                               ("cargo-volume", "cargo-volume/report-link")):
            with self.subTest(target=target, output=output):
                self.start(CARGO_TARGET_DIR=target, BOT_GATE_OUT_DIR=output)
                self.assertEqual(self.job.wait(timeout=10), 2, self.log.read_text())
                self.assertIn("overlaps Cargo target", self.log.read_text())
                self.assertFalse(any(self.root.glob("*.pid")))
                self.assertTrue((gate / "cargo-link").is_symlink())
                self.assertTrue((cache / "report-link").is_symlink())
