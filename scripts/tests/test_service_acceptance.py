import json
import os
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stderr
from io import StringIO
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from release_assets import ReleaseError
from service_acceptance import verify_service, main


class NativeServiceAcceptance(unittest.TestCase):
    def test_real_registration_is_opt_in(self):
        with patch("service_acceptance.native_user_session") as preflight, redirect_stderr(StringIO()):
            with self.assertRaises(SystemExit) as raised:
                main(["--server", "server", "--probe", "probe"])
            self.assertEqual(raised.exception.code, 2)
            preflight.assert_not_called()

    def test_registration_restart_and_cleanup_use_only_the_fixture(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve() / "random-fixture"
            shell = ServiceShell(self, root)
            report = self.accept(shell)
            self.assertEqual(report["state"], "passed")
            self.assertEqual(shell.commands.count("service-start"), 2)
            self.assertEqual(shell.commands.count("service-stop"), 2)
            self.assertEqual(shell.commands.count("service-uninstall"), 1)
            self.assertEqual(shell.commands.count("credential logout"), 2)
            self.assertFalse(shell.credential_active)
            self.assertFalse(root.exists())

    def test_macos_waits_for_login_autostart_before_exercising_explicit_start(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve() / "launch-agent-fixture"
            shell = ServiceShell(self, root, autostart=True)
            report = self.accept(shell, platform="darwin")
            self.assertEqual(report["platform"], "darwin")
            self.assertEqual(shell.commands.count("service-start"), 2)
            self.assertEqual(shell.commands.count("service-stop"), 3)
            self.assertEqual(shell.commands.count("credential logout"), 3)
            self.assertLess(shell.commands.index("service-stop"), shell.commands.index("service-start"))

    def test_release_acceptance_pins_the_same_root_for_install_and_uninstall(self):
        with tempfile.TemporaryDirectory() as directory:
            parent = Path(directory).resolve()
            release_root = parent / "separate release"
            release_root.mkdir()
            shell = ServiceShell(self, parent / "fixture data", release_root=release_root)
            self.assertEqual(self.accept(shell)["state"], "passed")
            self.assertTrue(release_root.is_dir())
            self.assertFalse(shell.registered)

    def test_failed_acceptance_uninstalls_and_preserves_the_original_error(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve() / "failed-fixture"
            shell = ServiceShell(self, root, fail={"session get"})
            with self.assertRaisesRegex(ReleaseError, "session get"):
                self.accept(shell)
            self.assertEqual(shell.commands[-2:], ["credential logout", "service-uninstall"])
            self.assertFalse(shell.credential_active)
            self.assertFalse(shell.registered)
            self.assertFalse(root.exists())

    def test_ready_fixture_revokes_its_credential_when_status_authentication_fails(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve() / "auth-failed-fixture"
            shell = ServiceShell(self, root, fail={"server status"})
            with self.assertRaisesRegex(ReleaseError, "server status"):
                self.accept(shell)
            self.assertEqual(shell.commands[-2:], ["credential logout", "service-uninstall"])
            self.assertFalse(shell.credential_active)
            self.assertFalse(shell.registered)
            self.assertFalse(root.exists())

    def test_logout_failure_still_attempts_native_uninstall(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve() / "logout-failure"
            shell = ServiceShell(self, root, fail={"credential logout"})
            with self.assertRaisesRegex(ReleaseError, "credential logout.*data retained"):
                self.accept(shell)
            self.assertEqual(shell.commands.count("service-uninstall"), 1)
            self.assertFalse(shell.registered)
            self.assertTrue(root.is_dir())

    def test_partial_install_recovers_the_same_definition_before_uninstalling(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve() / "partial-fixture"
            shell = ServiceShell(self, root, partial=True)
            with self.assertRaisesRegex(ReleaseError, "service-install"):
                self.accept(shell)
            self.assertEqual(len(shell.installations), 2)
            self.assertEqual(shell.installations[0], shell.installations[1])
            self.assertFalse(shell.registered)
            self.assertFalse(root.exists())

    def test_cleanup_failure_retains_data_for_native_recovery(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve() / "cleanup-fixture"
            shell = ServiceShell(self, root, fail={"service-uninstall"})
            with self.assertRaisesRegex(ReleaseError, "data retained"):
                self.accept(shell)
            self.assertTrue(root.is_dir())
            self.assertTrue(shell.registered)

    @staticmethod
    def accept(shell, *, platform="linux"):
        shell.root.mkdir()
        with (
            patch("service_acceptance.subprocess.run", side_effect=shell.run),
            patch("service_acceptance.tempfile.mkdtemp", return_value=str(shell.root)),
            patch("service_acceptance.available_port", return_value=49152),
            patch("service_acceptance.require_closed_port"),
            patch("service_acceptance.tempfile.gettempdir", return_value=shell.root.parent),
            patch.dict(os.environ, {"CODEAGENT_BEARER_TOKEN": "unrelated", "CodeAgent_PROFILE": "ignored"}),
        ):
            return verify_service(Path("fixture-server"), Path("fixture-probe"), platform=platform,
                                  release_root=shell.release_root)


class ServiceShell:
    def __init__(self, test, root, *, fail=(), partial=False, autostart=False, release_root=None):
        self.test = test
        self.root = root
        self.commands = []
        self.installations = []
        self.registered = False
        self.state = None
        self.fail = set(fail)
        self.partial = partial
        self.autostart = autostart
        self.fixture_session = False
        self.credential_active = False
        self.release_root = release_root
        receipt = "service-registration-v2.json" if release_root else "service-registration-v1.sha256"
        self.receipt = root / "data" / receipt

    def run(self, argv, *, env, **_):
        exe, *args = map(str, argv)
        action = args[0] if exe == "fixture-server" else " ".join(args[2:4])
        self.commands.append(action)
        if exe == "fixture-server":
            self.test.assertEqual(Path(args[args.index("--data-dir") + 1]), self.root / "data")
            self.test.assertFalse(any(key.upper().startswith("CODEAGENT_") for key in env))
            if self.release_root and action in {"service-install", "service-uninstall"}:
                self.test.assertEqual(Path(args[args.index("--release-root") + 1]), self.release_root)
        else:
            self.test.assertEqual(exe, "fixture-probe")
            self.test.assertEqual(args[:2], ["127.0.0.1:49152", str(self.root)])
            self.test.assertFalse(any(key.upper().startswith("CODEAGENT_") for key in env))
        if action in self.fail:
            return subprocess.CompletedProcess(argv, 1, "", "fixture failure")
        payload = None
        if action == "service-install":
            self.installations.append(args)
            self.test.assertEqual(args[-2:], ["--bind", "127.0.0.1:49152"])
            data = self.root / "data"
            data.mkdir(exist_ok=True)
            self.registered = True
            if self.partial and len(self.installations) == 1:
                return subprocess.CompletedProcess(argv, 1, "", "")
            if self.autostart:
                self.state = "Ready"
                self.credential_active = True
            self.receipt.write_text("0" * 64, encoding="ascii")
        elif action == "service-start":
            self.state = "Ready"
            self.credential_active = True
        elif action == "service-stop":
            self.state = "Stopped"
        elif action == "service-status":
            if not self.registered:
                return subprocess.CompletedProcess(argv, 1, "", "")
            payload = {
                "registered": True, "instance_lock_held": self.state == "Ready",
                "last_state": None if self.state is None else {"state": self.state}
            }
        elif action == "server status":
            self.test.assertEqual(self.state, "Ready")
            self.test.assertTrue(self.credential_active)
            payload = {"status": "ready", "can_stop": False}
        elif action == "session create":
            self.fixture_session = True
            payload = {"id": "fixture-session"}
        elif action == "session get":
            self.test.assertTrue(self.fixture_session)
            self.test.assertEqual(args[4], "fixture-session")
            payload = {"id": "fixture-session", "title": "Native service acceptance"}
        elif action == "service-uninstall":
            self.registered = False
            self.state = "Stopped"
            self.receipt.unlink()
        elif action == "credential logout":
            self.test.assertEqual(self.state, "Ready")
            self.test.assertTrue(self.credential_active)
            self.credential_active = False
        else:
            self.test.fail(f"unexpected command: {action}")
        return subprocess.CompletedProcess(argv, 0, "" if payload is None else json.dumps(payload), "")
