import fnmatch
import os
from pathlib import Path
import re
import sys
import tempfile
import types
import unittest
from unittest.mock import patch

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

    def test_cargo_jobserver_token_accounting_and_inheritance(self):
        with desktop.cargo_jobserver({"CARGO_BUILD_JOBS": "8"}, max_tracks=2) as (env, tracks, release_slot):
            self.assertEqual(tracks, 2)
            self.assertNotIn("CARGO_BUILD_JOBS", env)
            self.assertIn("--jobserver-auth=fifo:", env["CARGO_MAKEFLAGS"])
            self.assertEqual(env["CARGO_MAKEFLAGS"], env["MAKEFLAGS"])
            fifo = Path(env["CARGO_MAKEFLAGS"].split("--jobserver-auth=fifo:", 1)[1])
            fd = os.open(fifo, os.O_RDONLY | os.O_NONBLOCK)
            try:
                initial = os.read(fd, 32)
                self.assertEqual(initial, b"+" * 6)
                release_slot()
                release_slot()  # idempotent
                extra = os.read(fd, 32)
                self.assertEqual(extra, b"+")
            finally:
                os.close(fd)

        inherited = {"CARGO_MAKEFLAGS": "-j --jobserver-auth=fifo:/tmp/existing", "CARGO_BUILD_JOBS": "8"}
        with desktop.cargo_jobserver(inherited, max_tracks=2) as (env, tracks, release_slot):
            self.assertEqual(tracks, 2)
            self.assertEqual(env["CARGO_MAKEFLAGS"], inherited["CARGO_MAKEFLAGS"])
            self.assertNotIn("CARGO_BUILD_JOBS", env)
            release_slot()

    def test_get_or_build_tui_caches_compiled_binary(self):
        calls = []
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            built_bin = root / "built-tui"
            built_bin.write_bytes(b"ELF_TUI_CACHE_TEST")
            cache_dir = root / "tui-bin-cache"
            target_dir = root / "tui-target"

            def fake_compile(workspace, toolchain, backend, target, packages, env, cache):
                calls.append((target, toolchain, env.get("RUSTUP_TOOLCHAIN")))
                return {"codeagent-tui": built_bin}

            with patch.object(desktop, "compile_product", side_effect=fake_compile):
                first = desktop.get_or_build_tui(
                    root, "a" * 40, "x86_64-unknown-linux-gnu", ("zigbuild",),
                    "1.100.1", "rustc 1.100.1\nhost: x86_64-unknown-linux-gnu",
                    cache_dir, target_dir, {},
                )
                second = desktop.get_or_build_tui(
                    root, "a" * 40, "x86_64-unknown-linux-gnu", ("zigbuild",),
                    "1.100.1", "rustc 1.100.1\nhost: x86_64-unknown-linux-gnu",
                    cache_dir, target_dir, {},
                )
            self.assertEqual(first, second)
            self.assertEqual(first.read_bytes(), b"ELF_TUI_CACHE_TEST")
            self.assertEqual(len(calls), 1)

    def test_build_packages_two_track_shared_installer_cache_and_deterministic_sums(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            tui_dir = root / "tui"
            tui_dir.mkdir()
            (tui_dir / "Cargo.toml").write_text("[package]\nname = 'codeagent-tui'\nversion = '0.1.0'\n")
            (tui_dir / "rust-toolchain.toml").write_text("[toolchain]\nchannel = '1.100.1'\n")
            dest = root / "dist"
            dest.mkdir()
            cache = root / "cache"
            installer_calls = []

            def fake_cmd(*args, workspace=None):
                if args[:2] == ("rustc", "+stable"):
                    return "rustc 1.100.0 (test)"
                if args[:2] == ("rustc", "+1.100.1"):
                    return "rustc 1.100.1 (test)\nhost: x86_64-unknown-linux-gnu\n"
                if args[:3] == ("git", "show", "-s"):
                    return "1765000000"
                raise AssertionError(f"unexpected command: {args}")

            def fake_compile(workspace, toolchain, backend, target, packages, env, target_cache):
                name = next(iter(packages))
                out = root / "bins" / target / name
                out.parent.mkdir(parents=True, exist_ok=True)
                out.write_bytes(f"{name}-{target}".encode())
                return {name: out}

            def fake_win_build(**kwargs):
                installer_calls.append(("win", kwargs["target_dir"], kwargs["skip_cargo_build"]))
                exe = kwargs["output_dir"] / f"CodeAgent-Setup-{kwargs['version']}-x64.exe"
                exe.write_bytes(b"MZ")
                return exe, "1" * 64

            def fake_linux_build(**kwargs):
                installer_calls.append((kwargs["target_platform"], kwargs["target_dir"], kwargs["skip_cargo_build"]))
                arch = "x64" if kwargs["target_platform"] == "linux-x64" else "arm64"
                run_path = kwargs["output_dir"] / f"CodeAgent-Setup-{kwargs['version']}-linux-{arch}.run"
                run_path.write_bytes(b"#!/bin/sh\n")
                install_sh = kwargs["output_dir"] / "install.sh"
                install_sh.write_bytes(b"#!/bin/sh\n")
                return run_path, ("2" if arch == "x64" else "3") * 64, install_sh

            win_stub = types.SimpleNamespace(
                InstallerBuildError=RuntimeError,
                build_windows_installer=fake_win_build,
            )
            linux_stub = types.SimpleNamespace(
                LinuxInstallerBuildError=RuntimeError,
                build_linux_installer=fake_linux_build,
            )

            with (
                patch.object(desktop, "check_source"),
                patch.object(desktop, "command_output", side_effect=fake_cmd),
                patch.object(desktop, "compile_product", side_effect=fake_compile),
                patch.object(desktop, "_load_installer_builder", side_effect=[win_stub, linux_stub]),
                patch.object(desktop, "prebuild_windows_installer", return_value=root / "win-ui.exe"),
                patch.object(desktop, "prebuild_linux_installer", return_value=root / "linux-cli"),
                patch.dict(os.environ, {"CARGO_BUILD_JOBS": "8"}, clear=False),
            ):
                desktop.build_packages(tui_dir, "a" * 40, "b" * 40, dest, cache)

            expected_installer_cache = cache / "installer"
            self.assertEqual(
                installer_calls,
                [
                    ("win", expected_installer_cache, True),
                    ("linux-x64", expected_installer_cache, True),
                    ("linux-arm64", expected_installer_cache, True),
                ],
            )
            sum_names = [line.split()[-1] for line in (dest / "SHA256SUMS").read_text().splitlines()]
            self.assertEqual(len(sum_names), 7)
            self.assertEqual(sum_names.count("install.sh"), 1)
            self.assertTrue(sum_names[0].endswith("-windows-x64.zip"))
            self.assertTrue(sum_names[1].endswith("-x64.exe"))
            self.assertTrue(sum_names[2].endswith("-linux-x64.zip"))
            self.assertTrue(sum_names[3].endswith("-linux-x64.run"))
            self.assertEqual(sum_names[4], "install.sh")
            self.assertTrue(sum_names[5].endswith("-linux-arm64.zip"))
            self.assertTrue(sum_names[6].endswith("-linux-arm64.run"))

    def test_build_packages_propagates_track_b_error(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            tui_dir = root / "tui"
            tui_dir.mkdir()
            (tui_dir / "Cargo.toml").write_text("[package]\nname = 'codeagent-tui'\nversion = '0.1.0'\n")
            (tui_dir / "rust-toolchain.toml").write_text("[toolchain]\nchannel = '1.100.1'\n")
            dest = root / "dist"
            dest.mkdir()
            cache = root / "cache"

            def fake_cmd(*args, workspace=None):
                if args[:2] == ("rustc", "+stable"):
                    return "rustc 1.100.0 (test)"
                if args[:2] == ("rustc", "+1.100.1"):
                    return "rustc 1.100.1 (test)\nhost: x86_64-unknown-linux-gnu\n"
                if args[:3] == ("git", "show", "-s"):
                    return "1765000000"
                raise AssertionError(f"unexpected command: {args}")

            def fake_compile(workspace, toolchain, backend, target, packages, env, target_cache):
                name = next(iter(packages))
                if name == "codeagent-tui":
                    raise desktop.ReleaseError("tui boom")
                out = root / "bins" / target / name
                out.parent.mkdir(parents=True, exist_ok=True)
                out.write_bytes(b"core")
                return {name: out}

            with (
                patch.object(desktop, "check_source"),
                patch.object(desktop, "command_output", side_effect=fake_cmd),
                patch.object(desktop, "compile_product", side_effect=fake_compile),
                patch.dict(os.environ, {
                    "CARGO_BUILD_JOBS": "8",
                    "CODEAGENT_SKIP_WINDOWS_INSTALLER": "1",
                    "CODEAGENT_SKIP_LINUX_INSTALLER": "1",
                }, clear=False),
            ):
                with self.assertRaisesRegex(desktop.ReleaseError, "tui boom"):
                    desktop.build_packages(tui_dir, "a" * 40, "b" * 40, dest, cache)

    def test_release_yml_declares_all_desktop_zips_and_installers(self):
        release_yml = (ROOT / ".ci/release.yml").read_text(encoding="utf-8")
        patterns = re.findall(r'-\s+(?:zip|file):\s+"([^"]+)"', release_yml)
        expected_patterns = {
            "codeagent-*-windows-x64.zip",
            "CodeAgent-Setup-*-x64.exe",
            "codeagent-*-linux-x64.zip",
            "CodeAgent-Setup-*-linux-x64.run",
            "codeagent-*-linux-arm64.zip",
            "CodeAgent-Setup-*-linux-arm64.run",
            "install*.sh",
        }
        self.assertEqual(set(patterns), expected_patterns)

        sample_artifacts = [
            "codeagent-2.4.0-windows-x64.zip",
            "CodeAgent-Setup-2.4.0-x64.exe",
            "codeagent-2.4.0-linux-x64.zip",
            "CodeAgent-Setup-2.4.0-linux-x64.run",
            "codeagent-2.4.0-linux-arm64.zip",
            "CodeAgent-Setup-2.4.0-linux-arm64.run",
            "install.sh",
        ]
        for artifact in sample_artifacts:
            self.assertTrue(
                any(fnmatch.fnmatchcase(artifact, pat) for pat in patterns),
                f"{artifact} is not matched by any .ci/release.yml package pattern",
            )

    def test_process_registry_isolates_concurrent_instances(self):
        terminated = []

        class FakeProc:
            def __init__(self, name):
                self.name = name

            def poll(self):
                return None

            def terminate(self):
                terminated.append(self.name)

        reg_a = desktop.ProcessRegistry()
        reg_b = desktop.ProcessRegistry()
        proc_a = FakeProc("a")
        proc_b = FakeProc("b")
        reg_a.register(proc_a)
        reg_b.register(proc_b)
        reg_a.terminate_all()
        self.assertEqual(terminated, ["a"])


if __name__ == "__main__":
    unittest.main()
