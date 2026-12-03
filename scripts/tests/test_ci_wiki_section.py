import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


SCRIPT = Path(__file__).resolve().parents[2] / ".ci/wiki-section.sh"


@unittest.skipUnless(sys.platform.startswith("linux"), "the CI script uses GNU date")
class WikiSection(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.body = Path(temp.name) / "stock.md"
        self.output = Path(temp.name) / "wiki.md"

    def generate(self, **context):
        env = {key: value for key, value in os.environ.items() if not key.startswith("CI_")}
        return subprocess.run(["bash", SCRIPT, self.body, self.output], env={**env, **context},
                              capture_output=True)

    def test_uses_build_start_in_beijing_and_preserves_body(self):
        self.body.write_bytes("本次构建基线\n\n存量明细\n".encode())
        result = self.generate(CI_BUILD_STARTED_EPOCH="57600", CI_PR_NUMBER="34", CI_BUILD_NUMBER="320")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.output.read_text(encoding="utf-8"),
                         "## 1970-01-02 00:00:00（北京时间）\n\nPR !34 · Jenkins 构建 #320\n\n"
                         "本次构建基线\n\n存量明细\n")

    def test_empty_stock_replaces_previous_section_with_zero_bytes(self):
        self.body.touch()
        self.output.write_bytes(b"stale")
        self.assertEqual(self.generate().returncode, 0)
        self.assertEqual(self.output.read_bytes(), b"")

    def test_missing_input_or_invalid_metadata_fails_without_publishing_partial_content(self):
        self.assertNotEqual(self.generate().returncode, 0)
        self.body.write_bytes(b"stock")
        for context in ({}, {"CI_BUILD_STARTED_EPOCH": "bad"}):
            with self.subTest(context=context):
                self.assertNotEqual(self.generate(**context).returncode, 0)
                self.assertFalse(self.output.exists())
                self.assertEqual(list(self.output.parent.iterdir()), [self.body])
