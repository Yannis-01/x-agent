"""Windows regressions for the Cargo cache trim script."""

import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time
import unittest


ROOT = Path(__file__).resolve().parents[2]
MEGABYTE = 1024 * 1024


@unittest.skipUnless(sys.platform == "win32", "requires Windows PowerShell")
class TrimCargoCacheTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        (self.root / "scripts").mkdir()
        self.script = self.root / "scripts" / "trim-cargo-cache.ps1"
        shutil.copyfile(ROOT / "scripts" / "trim-cargo-cache.ps1", self.script)

    def write(self, path, megabytes):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b"\0" * int(megabytes * MEGABYTE))
        return path

    def age(self, path, days):
        stamp = time.time() - days * 86400
        os.utime(path, (stamp, stamp))

    def invoke(self, *arguments):
        return subprocess.run(
            ["powershell.exe", "-NoProfile", "-ExecutionPolicy", "Bypass",
             "-File", str(self.script), *arguments],
            capture_output=True,
            timeout=120,
        )

    def target_with_artifacts(self, count):
        target = self.root / "cargo-target"
        (target / "debug").mkdir(parents=True)
        self.write(target / "debug" / "codeagent.exe", 0.01)
        artifacts = []
        for index in range(count):
            artifacts.append(self.write(target / "debug" / "deps" / f"crate-{index:02d}.rlib", 1))
        return target, artifacts

    def test_dry_run_keeps_every_artifact(self):
        target, artifacts = self.target_with_artifacts(6)
        result = self.invoke("-TargetDir", str(target), "-Scope", "target", "-MaxTargetGB", "0.002", "-DryRun")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(b"dry run", result.stdout)
        for artifact in artifacts:
            self.assertTrue(artifact.exists())

    def test_target_limit_trims_to_its_own_budget(self):
        target, artifacts = self.target_with_artifacts(8)
        result = self.invoke("-TargetDir", str(target), "-Scope", "target", "-MaxTargetGB", "0.003")
        self.assertEqual(result.returncode, 0, result.stderr)
        remaining = [path for path in artifacts if path.exists()]
        self.assertGreaterEqual(len(remaining), 2, "the cap leaves the newest artifacts")
        self.assertLessEqual(len(remaining), 3, "the cap removes the oldest artifacts first")
        self.assertTrue((target / "debug" / "codeagent.exe").exists(), "top-level binaries are not artifacts")

    def test_registry_limit_is_independent_from_the_target(self):
        target, artifacts = self.target_with_artifacts(4)
        home = self.root / "cargo-home"
        crates = []
        for index in range(4):
            name = f"crate-{index:02d}-1.0.0"
            crates.append(self.write(home / "registry" / "cache" / "rsproxy" / f"{name}.crate", 1))
            crates.append(self.write(home / "registry" / "src" / "rsproxy" / name / "lib.rs", 1))
        self.write(home / "registry" / "index" / "config.json", 0.001)
        result = self.invoke(
            "-Scope", "registry", "-CargoHome", str(home),
            "-TargetDir", str(target), "-MaxRegistryGB", "0.002",
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        remaining = [path for path in crates if path.exists()]
        self.assertGreaterEqual(len(remaining), 2)
        self.assertLessEqual(len(remaining), 4)
        self.assertTrue((home / "registry" / "index" / "config.json").exists(), "the registry index stays")
        for artifact in artifacts:
            self.assertTrue(artifact.exists(), "target artifacts are out of scope")

    def test_unfamiliar_directory_is_refused(self):
        directory = self.root / "notes"
        directory.mkdir()
        keep = self.write(directory / "keep.txt", 0.001)
        result = self.invoke("-TargetDir", str(directory), "-Scope", "target")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(b"does not look like a Cargo target", result.stderr)
        self.assertTrue(keep.exists())

    def test_locked_profile_is_refused_without_force(self):
        target, artifacts = self.target_with_artifacts(3)
        lock = target / "debug" / ".cargo-lock"
        lock.write_bytes(b"")
        with open(lock, "r+b"):
            result = self.invoke("-TargetDir", str(target), "-Scope", "target", "-MaxTargetGB", "0.001")
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertIn(b"is locked", result.stderr)
        for artifact in artifacts:
            self.assertTrue(artifact.exists())

    def test_age_limit_removes_stale_artifacts_without_a_size_limit(self):
        target, artifacts = self.target_with_artifacts(3)
        self.age(artifacts[0], 30)
        self.age(artifacts[1], 2)
        result = self.invoke(
            "-TargetDir", str(target), "-Scope", "target",
            "-MaxTargetGB", "0", "-TargetMaxAgeDays", "7",
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse(artifacts[0].exists())
        self.assertTrue(artifacts[1].exists())
        self.assertTrue(artifacts[2].exists())


if __name__ == "__main__":
    unittest.main()
