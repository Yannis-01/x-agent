"""Exercise the identity supplied to the desktop compiler without building TUI."""

import importlib.util
import os
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
source = Path(__file__).resolve().parents[2] / ".ci/package_desktop.py"
spec = importlib.util.spec_from_file_location("package_desktop", source)
desktop = importlib.util.module_from_spec(spec)
spec.loader.exec_module(desktop)


class DesktopBuildEnvironmentTests(unittest.TestCase):
    def test_pr_and_release_do_not_inherit_each_others_build_identity(self):
        host, pr = "CODEAGENT_BUILD", "CODEAGENT_PR_BUILD"
        inherited = {f"{key}_{field}": "stale" for key in (host, pr) for field in ("COMMIT", "TIME")}
        inherited.update(CODEAGENT3_VERSION="old", CARGO_TARGET_DIR="shared")
        for is_pr, prefix in ((True, pr), (False, host)):
            with self.subTest(is_pr=is_pr), patch.dict(os.environ, inherited, clear=True):
                env = desktop.core_build_environment("1.2.3", "abc123", "2026-12-12T00:00:00Z", is_pr=is_pr)
                self.assertEqual(env, {
                    "CARGO_TARGET_DIR": "shared",
                    "CODEAGENT3_VERSION": "1.2.3",
                    f"{prefix}_COMMIT": "abc123",
                    f"{prefix}_TIME": "2026-12-12T00:00:00Z",
                })
                self.assertEqual(dict(os.environ), inherited)
