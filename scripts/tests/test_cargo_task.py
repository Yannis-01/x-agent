"""Verify ownership and cleanup of a one-off Cargo target."""

from contextlib import redirect_stderr
from io import StringIO
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import cargo_task


class CargoTaskTests(unittest.TestCase):
    def test_reclaims_only_the_task_directory(self):
        for status, expected in ((0, 0), (27, 27), (-15, 143), (130, 130)):
            with self.subTest(status=status), tempfile.TemporaryDirectory() as directory:
                root = Path(directory).resolve()
                target_cache = root / "developer-target"
                build_cache = root / "developer-build"
                for cache in (target_cache, build_cache):
                    cache.mkdir()
                    (cache / "existing").write_text("keep")

                def run(command, *, env):
                    self.assertEqual(command, ["cargo", "check", "--locked"])
                    target = Path(env["CARGO_TARGET_DIR"])
                    self.assertEqual(target, Path(env["CARGO_BUILD_BUILD_DIR"]))
                    self.assertEqual(target.parent, root / "tmp")
                    (target / "output").touch()
                    if status == 130:
                        raise KeyboardInterrupt
                    return subprocess.CompletedProcess(command, status)

                with patch.object(cargo_task, "ROOT", root), patch.object(
                    cargo_task, "run_task", side_effect=run
                ), patch.dict(os.environ, {
                    "CARGO_TARGET_DIR": str(target_cache),
                    "CARGO_BUILD_BUILD_DIR": str(build_cache),
                }):
                    self.assertEqual(cargo_task.main(["--", "check", "--locked"]), expected)
                    self.assertEqual(os.environ["CARGO_TARGET_DIR"], str(target_cache))
                    self.assertEqual(os.environ["CARGO_BUILD_BUILD_DIR"], str(build_cache))

                self.assertEqual(list((root / "tmp").iterdir()), [])
                for cache in (target_cache, build_cache):
                    self.assertEqual((cache / "existing").read_text(), "keep")

    def test_explicit_target_directory_is_rejected_before_cargo_runs(self):
        with patch.object(cargo_task, "run_task") as run, redirect_stderr(StringIO()):
            with self.assertRaises(SystemExit) as raised:
                cargo_task.main(["check", "--target-dir", "external-target"])
        self.assertEqual(raised.exception.code, 2)
        run.assert_not_called()

    @unittest.skipUnless(os.name == "posix", "requires POSIX signals")
    def test_terminating_the_runner_reclaims_its_target(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            script = root / "scripts/cargo_task.py"
            script.parent.mkdir()
            shutil.copyfile(cargo_task.__file__, script)
            cargo = root / "cargo"
            cargo.write_text('#!/bin/sh\nprintf "%s" "$CARGO_TARGET_DIR" > "$READY_FILE"\nexec /bin/sleep 15\n')
            cargo.chmod(0o700)
            ready = root / "ready"
            env = {**os.environ, "PATH": str(root) + os.pathsep + os.environ["PATH"], "READY_FILE": str(ready)}

            with subprocess.Popen([sys.executable, "-B", script, "check"], cwd=root, env=env) as runner:
                deadline = time.monotonic() + 5
                while not ready.exists() and runner.poll() is None and time.monotonic() < deadline:
                    time.sleep(0.02)
                try:
                    self.assertTrue(ready.exists(), "Cargo task did not start")
                    runner.send_signal(signal.SIGTERM)
                    self.assertEqual(runner.wait(timeout=5), 143)
                    self.assertEqual(list((root / "tmp").iterdir()), [])
                finally:
                    if runner.poll() is None:
                        runner.terminate()
                        try:
                            runner.wait(timeout=5)
                        except subprocess.TimeoutExpired:
                            runner.kill()
