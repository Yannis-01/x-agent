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


class SidecarAssetTests(unittest.TestCase):
    def test_collected_plugin_host_sources_pass_the_release_layout(self):
        import tempfile

        import release_assets

        with tempfile.TemporaryDirectory() as root:
            packages = Path(root) / "ts-runtime" / "packages"
            files = {
                "core": ["src/main.ts", "src/channel.ts"],
                "adapter-codeagent": ["src/worker.ts"],
                # protocol 的入口导入 ajv standalone 生成的校验代码 validate.js。
                "protocol": ["src/boundary.ts", "src/validate.js"],
            }
            for package, sources in files.items():
                (packages / package / "src").mkdir(parents=True)
                (packages / package / "package.json").write_text("{}")
                for relative in sources:
                    (packages / package / relative).write_text("export {};\n")
            names = sorted(desktop.collect_sidecar_assets(Path(root)))
        self.assertIn("resources/sidecar/protocol/src/validate.js", names)
        rejected = [name for name in names if not release_assets.resource_name(name)]
        self.assertEqual(rejected, [])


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
