from pathlib import Path
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
if sys.platform.startswith("linux"):
    sys.path.insert(0, str(ROOT / ".ci"))
    sys.path.insert(0, str(ROOT / "scripts"))
    import wiki_desktop as desktop


@unittest.skipUnless(sys.platform.startswith("linux"), "Jenkins publishes from a Linux builder")
class WikiDesktopPublish(unittest.TestCase):
    def test_failed_build_preserves_previous_set_and_retry_replaces_it(self):
        with tempfile.TemporaryDirectory() as temp:
            dest = Path(temp) / "dist"
            dest.mkdir()
            old = dest / "codeagent-0.1.0-windows-x64.zip"
            old.write_bytes(b"previous")
            with self.assertRaisesRegex(RuntimeError, "compile failed"):
                with desktop.staged_output(dest) as stage:
                    (stage / "codeagent-0.2.0-windows-x64.zip").write_bytes(b"incomplete set")
                    raise RuntimeError("compile failed")
            self.assertEqual(old.read_bytes(), b"previous")
            self.assertEqual(list(Path(temp).iterdir()), [dest])
            with desktop.staged_output(dest) as stage:
                for platform in desktop.TARGETS:
                    (stage / f"codeagent-0.2.0-{platform}.zip").write_bytes(b"complete")
                (stage / "CodeAgent-Setup-0.2.0-x64.exe").write_bytes(b"MZinstaller")
                (stage / "CodeAgent-Setup-0.2.0-x64.exe.sha256").write_text("0" * 64 + "\n")
            self.assertFalse(old.exists())
            self.assertEqual(len(list(dest.iterdir())), 5)
            # Re-publishing into a directory containing existing installer artifacts must succeed.
            with desktop.staged_output(dest) as stage:
                for platform in desktop.TARGETS:
                    (stage / f"codeagent-0.3.0-{platform}.zip").write_bytes(b"complete2")
            self.assertEqual(len(list(dest.iterdir())), 3)

    def test_unrelated_files_in_an_existing_directory_are_preserved(self):
        with tempfile.TemporaryDirectory() as temp:
            dest = Path(temp) / "dist"
            dest.mkdir()
            keep = dest / "notes.txt"
            keep.write_text("keep")
            with self.assertRaisesRegex(desktop.ReleaseError, "notes.txt"):
                with desktop.staged_output(dest) as stage:
                    (stage / "codeagent-0.2.0-linux-x64.zip").touch()
            self.assertEqual(keep.read_text(), "keep")

    def test_overlapping_builds_get_private_targets_and_sequential_builds_reuse_the_cache(self):
        with tempfile.TemporaryDirectory() as temp:
            cache = Path(temp) / "cache"
            with desktop.cargo_output(cache) as first:
                (first / "artifact").write_bytes(b"first")
                with desktop.cargo_output(cache) as second:
                    self.assertNotEqual(first, second)
                    (second / "artifact").write_bytes(b"second")
                    self.assertEqual((first / "artifact").read_bytes(), b"first")
                self.assertFalse(second.exists())
            with desktop.cargo_output(cache) as next_build:
                self.assertEqual((next_build / "artifact").read_bytes(), b"first")


if __name__ == "__main__":
    unittest.main()
