"""核对 GitHub 原生门禁实际送给验签器的发行锚点。"""

import json
import os
import sys
import tempfile
import unittest
from pathlib import Path
from textwrap import dedent
from unittest.mock import patch


ROOT = Path(__file__).resolve().parents[2]
WINDOWS = "x86_64-pc-windows-msvc"
MACOS = "aarch64-apple-darwin"
sys.path.insert(0, str(ROOT / "scripts"))


class ReleaseCompatibilityWorkflow(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.bundle = self.root / "codeagent-signed-release"
        self.bundle.mkdir()
        workflow = ROOT / ".github/workflows/release-compatibility.yml"
        body = workflow.read_text(encoding="utf-8").split("          python -B - <<'PY'\n", 1)[1]
        self.code = compile(dedent(body.split("\n          PY", 1)[0]), str(workflow), "exec")

    def dispatch(self, target, previous, first, *, error=None):
        configuration = {
            "RUNNER_TEMP": str(self.root),
            "CANDIDATE_PUBLIC_KEY": "fixture-current",
            "PREVIOUS_PUBLIC_KEY": "fixture-previous",
            "PREVIOUS_SHA256_BY_TARGET": json.dumps(previous),
            "FIRST_RELEASE_SHA256_BY_TARGET": json.dumps(first),
        }
        with (patch.dict(os.environ, configuration),
              patch.object(sys, "path", sys.path.copy()),
              patch("release_build.native_identity", return_value=("rustc", target)),
              patch("release_compatibility.main", return_value=0) as run):
            with self.assertRaises(SystemExit) as stopped:
                exec(self.code, {})
            if error is not None:
                self.assertIn(error, str(stopped.exception.code))
                run.assert_not_called()
                return None
            self.assertEqual(stopped.exception.code, 0)
            run.assert_called_once()
            return run.call_args.args[0]

    def test_runner_uses_the_predecessor_for_its_exact_target(self):
        args = self.dispatch(WINDOWS, {WINDOWS: "a" * 64, MACOS: "b" * 64}, {})
        self.assertEqual(args[args.index("--expected-previous-sha256") + 1], "a" * 64)
        self.assertNotIn("--first-release-sha256", args)

    def test_first_release_for_new_target_does_not_use_another_targets_previous_key(self):
        args = self.dispatch(MACOS, {WINDOWS: "a" * 64}, {MACOS: "b" * 64})
        self.assertEqual(args[args.index("--first-release-sha256") + 1], "b" * 64)
        self.assertNotIn("--previous-archive", args)

    def test_previous_artifact_cannot_replace_a_missing_or_ambiguous_approval(self):
        (self.bundle / "previous.zip").touch()
        self.dispatch(WINDOWS, {MACOS: "a" * 64}, {WINDOWS: "b" * 64},
                      error="official predecessor ZIP SHA-256")
        self.dispatch(WINDOWS, {WINDOWS: "a" * 64}, {WINDOWS: "b" * 64},
                      error="cannot have both")
