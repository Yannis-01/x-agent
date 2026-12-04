"""Windows regressions for the local Core development script."""

import concurrent.futures
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import threading
import unittest


ROOT = Path(__file__).resolve().parents[2]


@unittest.skipUnless(sys.platform == "win32", "requires Windows PowerShell")
class DevScriptTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        scripts = self.root / "scripts"
        scripts.mkdir()
        self.script = scripts / "dev.ps1"
        shutil.copyfile(ROOT / "scripts" / "dev.ps1", self.script)
        self.env = os.environ.copy()
        self.env["LOCALAPPDATA"] = str(self.root)

    def invoke(self, mode):
        return subprocess.run(
            ["powershell.exe", "-NoProfile", "-ExecutionPolicy", "Bypass",
             "-File", str(self.script), mode],
            env=self.env,
            capture_output=True,
            timeout=30,
        )

    def test_first_concurrent_calls_reuse_one_complete_token(self):
        launch = threading.Barrier(6, timeout=10)

        def read_token():
            launch.wait()
            result = self.invoke("token")
            self.assertEqual(result.returncode, 0, result.stderr)
            return result.stdout.strip()

        with concurrent.futures.ThreadPoolExecutor(max_workers=6) as executor:
            tokens = list(executor.map(lambda _: read_token(), range(6)))
        self.assertEqual(len(set(tokens)), 1)
        self.assertRegex(tokens[0], rb"^[0-9a-f]{64}$")
        local = self.root / ".vscode" / ".local"
        self.assertEqual(sorted(path.name for path in local.iterdir()), ["server.env"])
        self.assertEqual((local / "server.env").read_bytes().strip(), b"CODEAGENT_BEARER_TOKEN=" + tokens[0])

    def test_launch_uses_cargo_artifact_in_custom_target_directory(self):
        tools = self.root / "tools"
        tools.mkdir()
        executable = self.root / "custom target \u6d4b\u8bd5" / "debug" / "core-fixture.cmd"
        executable.parent.mkdir(parents=True)
        executable.write_text("@echo CORE_ARTIFACT_SELECTED\n@exit /b 23\n", encoding="ascii")
        product = executable.with_name("codeagent.exe")
        fixture = tools / "cargo_fixture.py"
        fixture.write_text(
            "import json, os\n"
            "for name, variable in [('codeagent', 'DEV_TEST_PRODUCT'), ('codeagent-core', 'DEV_TEST_ARTIFACT')]:\n"
            "    print(json.dumps({'reason': 'compiler-artifact', 'target': {'name': name},"
            " 'executable': os.environ[variable]}, ensure_ascii=False))\n",
            encoding="ascii",
        )
        (tools / "cargo.cmd").write_text(
            '@"%DEV_TEST_PYTHON%" "%DEV_TEST_CARGO_FIXTURE%"\n',
            encoding="ascii",
        )
        self.env.update({
            "PATH": str(tools) + os.pathsep + self.env["PATH"],
            "CARGO_TARGET_DIR": str(executable.parent.parent),
            "DEV_TEST_ARTIFACT": str(executable),
            "DEV_TEST_PRODUCT": str(product),
            "DEV_TEST_CARGO_FIXTURE": str(fixture),
            "DEV_TEST_PYTHON": sys.executable,
            "PYTHONIOENCODING": "utf-8",
        })
        for mode in ("run", "online"):
            with self.subTest(mode=mode):
                result = self.invoke(mode)
                self.assertEqual(result.returncode, 23, result.stderr)
                self.assertIn(b"CORE_ARTIFACT_SELECTED", result.stdout)
        result = self.invoke("cli-build")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.decode("utf-8").rstrip("\r\n"), str(product))


if __name__ == "__main__":
    unittest.main()
