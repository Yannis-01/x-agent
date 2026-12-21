import os
import shutil
import signal
import socket
import sys
import tempfile
import time
import unittest
import zipfile
from datetime import datetime
from hashlib import sha256
from pathlib import Path
from subprocess import CompletedProcess
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from release_assets import (  # noqa: E402
    SIGN_DOMAIN, TAR_SIGN_DOMAIN, ReleaseError, archive_snapshot, inspect_archive,
    installer_signature_request, package, public_roots, release_bundle, sign_archive, signature_request, verify_archive,
    tui_executable_names, write_tar_zst,
)
from release import arguments as release_arguments  # noqa: E402
from release_smoke import smoke_tui, tui_forwarding_probe  # noqa: E402

# RFC 8032 已公开的向量，不用于发行。夹具只写临时目录。
SEED = bytes.fromhex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
PUBLIC = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"


def fixture_keys(root):
    private = root / "fixture-key.der"
    public = root / "fixture-pub.der"
    private.write_bytes(bytes.fromhex("302e020100300506032b657004220420") + SEED)
    public.write_bytes(bytes.fromhex("302a300506032b6570032100") + bytes.fromhex(PUBLIC))
    return private, public


class ReleaseAssets(unittest.TestCase):
    def test_online_delivery_budget_does_not_shrink_offline_verification(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            private, public = fixture_keys(root)
            archive = root / "candidate.zip"
            package(archive, self.assets(), self.metadata())
            signature = root / "candidate.sig"
            sign_archive(archive, private, public, signature)
            size = archive.stat().st_size
            # 新制品的在线交付沿用下载端预算，超限在验签前拒绝。
            with patch("release_assets.MAX_ARCHIVE", size - 1):
                with self.assertRaisesRegex(ReleaseError, "exceeds its byte budget"):
                    verify_archive(archive, signature, public)
                # 历史制品的离线核验沿用原有预算，同一归档仍可读取。
                with archive_snapshot(archive) as (snapshot, _):
                    self.assertEqual(os.fstat(snapshot.fileno()).st_size, size)
                with release_bundle(archive) as bundle:
                    self.assertIn("release.json", bundle.namelist())
                with self.assertRaisesRegex(ReleaseError, "exceeds budget"):
                    with release_bundle(archive, maximum=size - 1):
                        pass
            self.assertIn("files", verify_archive(archive, signature, public))

    def test_verify_archive_rechecks_expiration_after_smoke(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            private, public = fixture_keys(root)
            archive = root / "candidate.zip"
            package(archive, self.assets(), self.metadata())
            signature = root / "candidate.sig"
            sign_archive(archive, private, public, signature)
            with patch("release_assets.require_release_validity",
                       side_effect=[None, ReleaseError("candidate expired after smoke")]):
                with self.assertRaisesRegex(ReleaseError, "expired after smoke"):
                    verify_archive(archive, signature, public, smoke=lambda *_: None)

    def test_installer_signature_cli_accepts_windows_targets(self):
        options = release_arguments([
            "installer-signature-request", "--installer", "setup.exe",
            "--target", "x86_64-pc-windows-msvc", "--output", "setup.message",
        ])
        self.assertEqual(options.command, "installer-signature-request")
        self.assertEqual(options.target, "x86_64-pc-windows-msvc")

    def test_legacy_installer_signature_request_binds_exact_bytes_and_platform(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            installer = root / "installer.run"
            data = b"#!/bin/sh\nprintf '%s' fixture\n"
            installer.write_bytes(data)
            messages = []
            for target, platform in (
                ("x86_64-unknown-linux-gnu", b"x64"),
                ("aarch64-unknown-linux-gnu", b"arm64"),
            ):
                output = root / (target + ".msg")
                installer_signature_request(installer, target, output)
                message = output.read_bytes()
                self.assertEqual(message, b"codeagent.release-linux-" + platform
                                 + b"-installer.v1\0" + sha256(data).digest())
                messages.append(message)
                with self.assertRaises(ReleaseError):
                    installer_signature_request(installer, target, output)
            self.assertNotEqual(*messages)
            installer.write_bytes(b"MZ\x90\x00windows-fixture")
            for target in ("x86_64-pc-windows-msvc", "aarch64-pc-windows-msvc"):
                output = root / (target + ".msg")
                installer_signature_request(installer, target, output)
                self.assertEqual(output.read_bytes(), b"codeagent.release-windows-installer.v1\0"
                                 + sha256(installer.read_bytes()).digest())
            installer.write_bytes(b"PK\x03\x04 is an archive")
            with self.assertRaises(ReleaseError):
                installer_signature_request(installer, "aarch64-unknown-linux-gnu", root / "bad")

    def assets(self):
        from hashlib import sha256

        descriptor = b"synthetic descriptor bytes"
        roots = b'[{"key_id":"fixture-only","public_key_hex":"' + PUBLIC.encode() + b'"}]'
        return {
            "bin/codeagent-server.exe": b"server-fixture",
            "bin/codeagent-client.exe": b"client-fixture",
            "bin/codeagent-tui.exe": b"tui-fixture",
            "config/default.yaml": b"{}\n",
            "config/plugin-trust-roots.json": public_roots(roots),
            "migrations/001_base.sql": b"CREATE TABLE fixture (id INTEGER);",
            "proto/codeagent/v1/descriptor.pb": descriptor,
            "proto/codeagent/v1/descriptor.sha256": f"{sha256(descriptor).hexdigest()}  descriptor.pb\n".encode(),
            "proto/codeagent/v1/worker/worker.proto": b'syntax = "proto3";',
            "schemas/codeagent/v1/common/EventEnvelope.schema.json": b"{}",
            "docs/operations-and-delivery.md": b"fixture",
            "Cargo.lock": b"fixture",
        }

    def metadata(self):
        return {"target": "x86_64-pc-windows-msvc", "version": "0.1.0", "revision": "c" * 40,
                "source_dirty": False, "rustc": "rustc 1.100.0"}

    def test_product_service_layout_is_distinct_from_legacy_and_desktop(self):
        with tempfile.TemporaryDirectory() as temporary:
            archive = Path(temporary, "core.zip")
            assets = {name: data for name, data in self.assets().items() if not name.startswith("bin/")}
            assets["bin/codeagent.exe"] = b"product"
            with self.assertRaises(ReleaseError):
                package(archive, assets, self.metadata())
            with self.assertRaises(ReleaseError):
                package(archive, {**assets, "bin/codeagent-server.exe": b"old"},
                        self.metadata(), format_version=2)
            package(archive, assets, self.metadata(), format_version=2)
            manifest = inspect_archive(archive)
            self.assertEqual(manifest["format_version"], 2)
            self.assertEqual(set(manifest["files"]), set(assets))

    def test_standalone_tui_package_binds_both_binaries_and_source_revisions(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            private, public = fixture_keys(root)
            for target, suffix in (("x86_64-pc-windows-msvc", ".exe"),
                                   ("aarch64-apple-darwin", ""),
                                   ("x86_64-unknown-linux-gnu", "")):
                with self.subTest(target=target):
                    archive = root / f"{target}.zip"
                    signature = root / f"{target}.zip.sig"
                    entry = f"bin/codeagent{suffix}"
                    tui = f"bin/tui/codeagent-tui{suffix}"
                    assets = {entry: b"product-launcher", tui: b"independent-tui"}
                    identity = {
                        **self.metadata(),
                        "target": target,
                        "tui_revision": "a" * 40,
                        "sidecar_revision": "b" * 40,
                    }
                    with self.assertRaises(ReleaseError):
                        package(archive, {entry: assets[entry]}, identity)
                    with self.assertRaises(ReleaseError):
                        package(archive, {entry: assets[entry], f"bin/codeagent-tui{suffix}": b"debug"}, identity)
                    package(archive, assets, identity)
                    sign_archive(archive, private, public, signature)
                    manifest = verify_archive(archive, signature, public)
                    self.assertEqual(manifest["revision"], identity["revision"])
                    self.assertEqual(manifest["tui_revision"], identity["tui_revision"])
                    self.assertEqual(
                        manifest["sidecar_revision"], identity["sidecar_revision"]
                    )
                    self.assertEqual(set(manifest["files"]), set(assets))

    def test_native_product_is_a_regular_executable_in_zip_and_tar(self):
        import stat
        with tempfile.TemporaryDirectory() as temporary:
            for target in ("aarch64-apple-darwin", "x86_64-unknown-linux-gnu", "x86_64-pc-windows-msvc"):
                entry, tui = tui_executable_names(target)
                assets = {entry: b"native core", tui: b"native tui"}
                identity = {**self.metadata(), "target": target, "tui_revision": "a" * 40}
                archive = Path(temporary, target + ".zip")
                package(archive, assets, identity)
                with self.subTest(target=target), zipfile.ZipFile(archive) as bundle:
                    self.assertEqual(inspect_archive(archive)["format_version"], 1)
                    self.assertEqual(bundle.read(entry), assets[entry])
                    self.assertEqual(bundle.getinfo(entry).external_attr >> 16, stat.S_IFREG | 0o755)
                if not entry.endswith(".exe") and shutil.which("zstd"):
                    archive = Path(temporary, target + ".tar.zst")
                    package(archive, assets, identity)
                    with release_bundle(archive) as bundle:
                        self.assertTrue(bundle.members[entry].isreg())
                        self.assertEqual(bundle.read(entry), assets[entry])

    def test_standalone_tui_smoke_checks_forwarding_and_session_id_creation(self):
        with tempfile.TemporaryDirectory() as temporary:
            archive = Path(temporary) / "tui.zip"
            package(archive, {"bin/codeagent.exe": b"launcher", "bin/tui/codeagent-tui.exe": b"tui"},
                    {**self.metadata(), "tui_revision": "a" * 40})
            manifest = inspect_archive(archive)
            for option, validation, output in (("--sessions", True, True), ("--session-id", True, True),
                                                ("--sessions", False, True), ("--sessions", True, False)):
                responses = [
                    CompletedProcess([], 0, stdout="0.1.0 (CodeAgent)\n"),
                    CompletedProcess([], 0, stdout="codeagent-tui 0.1.0\n"),
                ]
                probes = [
                    (2, f"codeagent-tui: launch argument 1: {option} requires a value\n"),
                    (1, "codeagent-tui: launch argument 1: invalid value for --session-id\n" if validation else "unknown launch option"),
                    (2, "codeagent-tui: launch argument 1: invalid value for --output-format\n" if output else "unknown launch option"),
                ]
                with (
                    self.subTest(option=option, validation=validation, output=output),
                    patch("release_smoke.subprocess.run", side_effect=responses),
                    patch("release_smoke.tui_forwarding_probe", side_effect=probes) as probe,
                ):
                    if not validation:
                        with self.assertRaisesRegex(ReleaseError, "does not validate --session-id as a UUID"):
                            smoke_tui(archive, manifest)
                    elif not output:
                        with self.assertRaisesRegex(ReleaseError, "did not forward the output format"):
                            smoke_tui(archive, manifest)
                    else:
                        smoke_tui(archive, manifest)
                    invocations = [[command[0].name, *command[1:]] for call in probe.call_args_list
                                   for command in call.args]
                    self.assertEqual(invocations[:2], [["codeagent.exe", "--sessions"],
                                                        ["codeagent-tui.exe", "--session-id", "invalid"]])
                    if validation:
                        self.assertEqual(invocations[2], ["codeagent.exe", "--output-format", "invalid", "probe"])

    def test_tui_forwarding_timeout_stops_the_launched_client(self):
        client_source = """
import pathlib, socket, sys, time
with socket.socket() as listener:
    listener.bind(("127.0.0.1", 0))
    listener.listen()
    pathlib.Path(sys.argv[1]).write_text(str(listener.getsockname()[1]), encoding="ascii")
    time.sleep(20)
"""
        launcher_source = """
import subprocess, sys, time
subprocess.Popen([sys.executable, "-c", sys.argv[1], sys.argv[2]])
time.sleep(20)
"""
        with tempfile.TemporaryDirectory() as temporary:
            ready = Path(temporary) / "port"
            with self.assertRaisesRegex(ReleaseError, "timed out while forwarding"):
                tui_forwarding_probe([sys.executable, "-c", launcher_source, client_source, ready],
                                     cwd=temporary, env=os.environ, timeout=3)
            port = int(ready.read_text(encoding="ascii"))
            deadline = time.monotonic() + 1
            while time.monotonic() < deadline:
                with socket.socket() as probe:
                    probe.settimeout(0.1)
                    if probe.connect_ex(("127.0.0.1", port)) != 0:
                        return
                time.sleep(0.02)
            self.fail("the probe's child was still listening after timeout cleanup")

    @unittest.skipUnless(os.name == "posix", "POSIX uses an isolated process group")
    def test_tui_forwarding_interrupt_cleans_the_group_and_propagates(self):
        with patch("release_smoke.subprocess.Popen") as create, patch("release_smoke.os.killpg") as kill_group:
            process = create.return_value.__enter__.return_value
            process.pid = 123
            process.wait.side_effect = [KeyboardInterrupt, -signal.SIGKILL]
            process.poll.return_value = -signal.SIGKILL
            with self.assertRaises(KeyboardInterrupt):
                tui_forwarding_probe(["codeagent", "--sessions"], cwd=None, env=None)
            kill_group.assert_called_once_with(process.pid, signal.SIGKILL)
            self.assertEqual(process.wait.call_count, 2)

    @unittest.skipUnless(os.name == "posix", "POSIX routes SIGTERM through the verifier")
    def test_tui_forwarding_sigterm_cleans_the_group_and_restores_the_handler(self):
        previous = signal.getsignal(signal.SIGTERM)
        with patch("release_smoke.subprocess.Popen") as create, patch("release_smoke.os.killpg") as kill_group:
            process = create.return_value.__enter__.return_value
            process.pid = 123
            process.wait.return_value = -signal.SIGKILL
            process.poll.return_value = -signal.SIGKILL

            def enter_process():
                signal.raise_signal(signal.SIGTERM)
                return process

            create.return_value.__enter__.side_effect = enter_process
            with self.assertRaises(SystemExit) as stopped:
                tui_forwarding_probe(["codeagent", "--sessions"], cwd=None, env=None)
            self.assertEqual(stopped.exception.code, 128 + signal.SIGTERM)
            kill_group.assert_called_once_with(process.pid, signal.SIGKILL)
            process.wait.assert_called_once_with()
        self.assertEqual(signal.getsignal(signal.SIGTERM), previous)

    @unittest.skipUnless(os.name == "posix", "POSIX routes SIGTERM through the verifier")
    def test_tui_forwarding_sigterm_during_diagnostics_cancels_the_probe(self):
        previous = signal.getsignal(signal.SIGTERM)
        with (
            patch("release_smoke.subprocess.Popen") as create,
            patch("release_smoke.tempfile.TemporaryFile") as output,
            patch("release_smoke.os.killpg") as kill_group,
        ):
            process = create.return_value.__enter__.return_value
            process.wait.return_value = 2

            def read_diagnostic():
                signal.raise_signal(signal.SIGTERM)
                return "codeagent-tui: launch argument 1: --sessions requires a value"

            output.return_value.__enter__.return_value.read.side_effect = read_diagnostic
            with self.assertRaises(SystemExit) as stopped:
                tui_forwarding_probe(["codeagent", "--sessions"], cwd=None, env=None)
            self.assertEqual(stopped.exception.code, 128 + signal.SIGTERM)
            kill_group.assert_not_called()
        self.assertEqual(signal.getsignal(signal.SIGTERM), previous)

    def test_deterministic_bundle_requires_an_independent_public_key_and_valid_signature(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            left, right = root / "a.zip", root / "b.zip"
            assets = self.assets()
            build_time = "2026-11-24T08:00:00Z"
            package(left, assets, self.metadata(), build_time=build_time)
            package(right, dict(reversed(list(assets.items()))), self.metadata(), build_time=build_time)
            self.assertEqual(left.read_bytes(), right.read_bytes())
            private, public = fixture_keys(root)
            signature = root / "a.zip.sig"
            sign_archive(left, private, public, signature)
            manifest = verify_archive(left, signature, public)
            self.assertEqual(manifest["target"], "x86_64-pc-windows-msvc")
            self.assertNotIn("build_time", manifest)
            with zipfile.ZipFile(right, "a") as archive:
                self.assertEqual(archive.comment, b"CodeAgent-Build-Time: 2026-11-24T08:00:00Z")
                archive.comment = b"CodeAgent-Build-Time: 2026-11-24T08:00:01Z"
            with self.assertRaises(ReleaseError):
                verify_archive(right, signature, public)
            other_public = root / "other-fixture-public.der"
            other_public.write_bytes(bytes.fromhex("302a300506032b65700321003d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c"))
            with self.assertRaises(ReleaseError):
                verify_archive(left, signature, other_public)
            with zipfile.ZipFile(right, "a") as archive:
                archive.writestr("unexpected.txt", "tampered")
            with self.assertRaises(ReleaseError):
                verify_archive(right, signature, public)
            with self.assertRaises(ReleaseError):
                package(left, assets, self.metadata())

    def test_packaging_rejects_unapproved_paths_and_wrong_descriptor_digest(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary, "unsigned.zip")
            for extra in ["../private.pem", "config/internal.key", "BIN/codeagent-client.exe"]:
                assets = self.assets()
                assets[extra] = b"should not enter an artifact"
                with self.assertRaises(ReleaseError):
                    package(path, assets, self.metadata())
                self.assertFalse(path.exists())
            assets = self.assets()
            assets["proto/codeagent/v1/descriptor.pb"] = b"descriptor differs from the pin"
            with self.assertRaises(ReleaseError):
                package(path, assets, self.metadata())

    def test_bundled_ripgrep_is_accepted_and_marked_executable(self):
        import stat
        from release_assets import executable_names, ripgrep_name, vendored_ripgrep
        with tempfile.TemporaryDirectory() as temporary:
            for target in ("aarch64-apple-darwin", "x86_64-unknown-linux-gnu", "x86_64-pc-windows-msvc"):
                entry = ripgrep_name(target)
                # The executables must carry the names of the archive's own target.
                resources = {name: data for name, data in self.assets().items() if not name.startswith("bin/")}
                assets = {**resources, entry: vendored_ripgrep(target),
                          **{name: b"fixture" for name in executable_names(target)}}
                identity = {**self.metadata(), "target": target}
                archive = Path(temporary, target + ".zip")
                package(archive, assets, identity)
                with self.subTest(target=target), zipfile.ZipFile(archive) as bundle:
                    self.assertEqual(inspect_archive(archive)["files"][entry], sha256(assets[entry]).hexdigest())
                    self.assertEqual(bundle.getinfo(entry).external_attr >> 16, stat.S_IFREG | 0o755)

    def test_bundled_ripgrep_must_match_the_vendored_copy(self):
        from release_assets import ripgrep_name
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary, "unsigned.zip")
            assets = {**self.assets(), ripgrep_name(self.metadata()["target"]): b"a different ripgrep"}
            with self.assertRaises(ReleaseError):
                package(path, assets, self.metadata())
            self.assertFalse(path.exists())

    def test_a_release_without_bundled_ripgrep_stays_valid(self):
        # Archives published before ripgrep was bundled must still verify.
        with tempfile.TemporaryDirectory() as temporary:
            archive = Path(temporary, "legacy.zip")
            package(archive, self.assets(), self.metadata())
            self.assertNotIn("bin/rg.exe", inspect_archive(archive)["files"])

    def test_a_desktop_package_carries_the_vendored_ripgrep_for_the_installers(self):
        from release_assets import ripgrep_name, vendored_ripgrep
        with tempfile.TemporaryDirectory() as temporary:
            target = self.metadata()["target"]
            entry, tui = tui_executable_names(target)
            ripgrep = ripgrep_name(target)
            assets = {entry: b"native core", tui: b"native tui",
                      ripgrep: vendored_ripgrep(target)}
            identity = {**self.metadata(), "tui_revision": "a" * 40}
            archive = Path(temporary, "desktop.zip")
            package(archive, assets, identity)
            with zipfile.ZipFile(archive) as bundle:
                self.assertEqual(bundle.read(ripgrep), vendored_ripgrep(target))
                self.assertEqual(bundle.read(entry), b"native core")

    def test_a_desktop_package_rejects_a_ripgrep_that_is_not_the_vendored_copy(self):
        from release_assets import ripgrep_name
        with tempfile.TemporaryDirectory() as temporary:
            target = self.metadata()["target"]
            entry, tui = tui_executable_names(target)
            assets = {entry: b"native core", tui: b"native tui",
                      ripgrep_name(target): b"a different ripgrep"}
            identity = {**self.metadata(), "tui_revision": "a" * 40}
            with self.assertRaises(ReleaseError):
                package(Path(temporary, "desktop.zip"), assets, identity)

    def test_signed_expiration_is_checked_on_signature_request_and_verification(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            private, public = fixture_keys(root)
            archive, signature = root / "release.zip", root / "release.zip.sig"
            built, expires = "2000-01-01T00:00:00Z", "2000-01-02T00:00:00Z"
            package(archive, self.assets(), self.metadata(), build_time=built, expires_at=expires)
            cutoff = datetime.fromisoformat(expires).timestamp()
            with patch("release_assets.time", return_value=cutoff - 1):
                signature_request(archive, root / "release.msg")
                sign_archive(archive, private, public, signature)
                self.assertEqual(verify_archive(archive, signature, public)["expires_at"], expires)
            with patch("release_assets.time", return_value=cutoff):
                with self.assertRaisesRegex(ReleaseError, "has expired"):
                    verify_archive(archive, signature, public)
                with self.assertRaisesRegex(ReleaseError, "has expired"):
                    signature_request(archive, root / "expired.msg")
                with self.assertRaisesRegex(ReleaseError, "has expired"):
                    sign_archive(archive, private, public, root / "expired.sig")
            for invalid in (built, "2000-01-02T00:00:00+00:00", "2000-02-30T00:00:00Z"):
                with self.subTest(expiration=invalid), self.assertRaises(ReleaseError):
                    package(root / "invalid.zip", self.assets(), self.metadata(),
                            build_time=built, expires_at=invalid)
            self.assertFalse((root / "invalid.zip").exists())

    def test_signed_calendar_release_keeps_the_exact_version(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            private, public = fixture_keys(root)
            archive = root / "release.zip"
            signature = root / "release.zip.sig"
            identity = {**self.metadata(), "version": "1.2605.04.01"}
            package(archive, self.assets(), identity)
            sign_archive(archive, private, public, signature)
            self.assertEqual(verify_archive(archive, signature, public)["version"], identity["version"])
            for invalid in ("1.2605.04.01/..", r"1.2605.04.01\..", "1.2605..01", "1.2605.04.01."):
                with self.subTest(version=invalid), self.assertRaises(ReleaseError):
                    package(root / "invalid.zip", self.assets(), {**identity, "version": invalid})
            self.assertFalse((root / "invalid.zip").exists())

    @unittest.skipUnless(shutil.which("zstd"), "the zstd CLI is required for tar.zst packaging")
    def test_tar_release_is_deterministic_and_has_its_own_signature_domain(self):
        from hashlib import sha256

        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            left, right = root / "a.tar.zst", root / "b.tar.zst"
            zip_path = root / "a.zip"
            assets = {name.removesuffix(".exe"): value for name, value in self.assets().items()}
            identity = {**self.metadata(), "target": "aarch64-apple-darwin"}
            build_time = "2026-11-24T08:00:00Z"
            expires_at = "2099-12-31T23:59:59Z"
            package(left, assets, identity, build_time=build_time, expires_at=expires_at)
            package(right, dict(reversed(list(assets.items()))), identity,
                    build_time=build_time, expires_at=expires_at)
            self.assertEqual(left.read_bytes(), right.read_bytes())
            message = root / "request"
            signature_request(left, message)
            self.assertEqual(message.read_bytes(), TAR_SIGN_DOMAIN + sha256(left.read_bytes()).digest())
            private, public = fixture_keys(root)
            tar_signature = root / "a.tar.zst.sig"
            zip_signature = root / "a.zip.sig"
            sign_archive(left, private, public, tar_signature)
            package(zip_path, assets, identity, build_time=build_time, expires_at=expires_at)
            sign_archive(zip_path, private, public, zip_signature)
            self.assertEqual(verify_archive(left, tar_signature, public),
                             verify_archive(zip_path, zip_signature, public))
            with release_bundle(left) as bundle:
                self.assertEqual(bundle.read("bin/codeagent-server"), b"server-fixture")
            with self.assertRaises(ReleaseError):
                verify_archive(left, zip_signature, public)
            with self.assertRaises(ReleaseError):
                package(root / "windows.tar.zst", self.assets(), self.metadata())

    def test_tar_manifest_is_included_in_the_payload_budget(self):
        with tempfile.TemporaryDirectory() as temporary, patch("release_assets.MAX_TAR_PAYLOAD", 100):
            output = Path(temporary) / "over-budget.tar.zst"
            with self.assertRaises(ReleaseError):
                write_tar_zst(output, {"bin/codeagent-server": b"x" * 90},
                              {"version": "1.0.0"}, None)
            self.assertFalse(output.exists())

    def test_bootstrap_variant_requires_both_update_tools(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            archive = root / "bootstrap.zip"
            assets = self.assets()
            assets["bin/codeagent-updater.exe"] = b"updater-fixture"
            with self.assertRaises(ReleaseError):
                package(archive, assets, self.metadata())
            assets["bin/codeagent-launcher.exe"] = b"launcher-fixture"
            package(archive, assets, self.metadata())
            private, public = fixture_keys(root)
            signature = root / "bootstrap.sig"
            sign_archive(archive, private, public, signature)
            manifest = verify_archive(archive, signature, public)
            self.assertIn("bin/codeagent-launcher.exe", manifest["files"])
            self.assertIn("bin/codeagent-updater.exe", manifest["files"])

    def test_signing_request_is_bound_to_exact_archive_and_validation_keeps_a_private_snapshot(self):
        from hashlib import sha256

        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            archive = root / "codeagent.zip"
            package(archive, self.assets(), self.metadata())
            message = root / "request.bin"
            signature_request(archive, message)
            self.assertEqual(message.read_bytes(), SIGN_DOMAIN + sha256(archive.read_bytes()).digest())
            with self.assertRaises(ReleaseError):
                signature_request(archive, message)
            private, public = fixture_keys(root)
            signature = root / "release.sig"
            sign_archive(archive, private, public, signature)

            def smoke(snapshot, manifest):
                archive.write_bytes(b"changed during validation")
                self.assertEqual(manifest["target"], self.metadata()["target"])
                with zipfile.ZipFile(snapshot) as bundle:
                    self.assertEqual(bundle.read("bin/codeagent-server.exe"), b"server-fixture")

            verify_archive(archive, signature, public, smoke)
            with self.assertRaises(ReleaseError):
                verify_archive(archive, signature, public)


if __name__ == "__main__":
    unittest.main()
