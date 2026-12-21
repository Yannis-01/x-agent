"""Tests for packaging/linux-installer/scripts/build_installer.py and CI integration."""

from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import types
import unittest
import zipfile

ROOT = Path(__file__).resolve().parents[2]
LINUX_BUILD_SCRIPT = ROOT / "packaging/linux-installer/scripts/build_installer.py"


def load_linux_builder():
    spec = importlib.util.spec_from_file_location("codeagent_linux_installer_build_test", LINUX_BUILD_SCRIPT)
    assert spec and spec.loader
    mod = importlib.util.module_from_spec(spec)
    sys.modules["codeagent_linux_installer_build_test"] = mod
    spec.loader.exec_module(mod)
    return mod


def find_posix_sh() -> Path | None:
    # Prefer Git Bash / MSYS sh on Windows over WSL's System32\bash.exe shim.
    candidates: list[str | None] = [
        r"C:\Program Files\Git\bin\sh.exe",
        r"C:\Program Files\Git\usr\bin\sh.exe",
        shutil.which("sh"),
        shutil.which("bash"),
    ]
    for candidate in candidates:
        if not candidate:
            continue
        lower = candidate.lower()
        if "system32" in lower or "windowsapps" in lower:
            continue
        path = Path(candidate)
        if path.is_file():
            return path
    return None


def find_bash() -> Path | None:
    candidates: list[str | None] = [
        r"C:\Program Files\Git\bin\bash.exe",
        r"C:\Program Files\Git\usr\bin\bash.exe",
        shutil.which("bash"),
    ]
    for candidate in candidates:
        if not candidate:
            continue
        lower = candidate.lower()
        if "system32" in lower or "windowsapps" in lower:
            continue
        path = Path(candidate)
        if path.is_file():
            return path
    return None


class LinuxInstallerBuildTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.mod = load_linux_builder()

    def test_cargo_build_spec_native_vs_zigbuild(self) -> None:
        cmd_native, target_x64, bin_x64 = self.mod.cargo_build_spec(
            target_platform="linux-x64",
            host_system="Linux",
            host_machine="x86_64",
            toolchain="stable",
        )
        self.assertEqual(target_x64, "x86_64-unknown-linux-gnu")
        self.assertEqual(bin_x64, "x86_64-unknown-linux-gnu/release/codeagent-installer-cli")
        self.assertEqual(cmd_native[:5], ["cargo", "+stable", "build", "--target", "x86_64-unknown-linux-gnu"])
        self.assertIn("--locked", cmd_native)

        cmd_cross, target_arm, bin_arm = self.mod.cargo_build_spec(
            target_platform="linux-arm64",
            host_system="Linux",
            host_machine="x86_64",
            toolchain="stable",
        )
        self.assertEqual(target_arm, "aarch64-unknown-linux-gnu")
        self.assertEqual(bin_arm, "aarch64-unknown-linux-gnu/release/codeagent-installer-cli")
        self.assertEqual(
            cmd_cross[:5],
            ["cargo", "+stable", "zigbuild", "--target", "aarch64-unknown-linux-gnu.2.28"],
        )

        cmd_win, _, _ = self.mod.cargo_build_spec(
            target_platform="linux-x64",
            host_system="Windows",
            host_machine="AMD64",
            toolchain="stable",
        )
        self.assertIn("zigbuild", cmd_win)
        self.assertIn("x86_64-unknown-linux-gnu.2.28", cmd_win)

    def test_stage_linux_payload_filters_platforms_and_sets_exec_bits(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            fake_win_root = tmp_path / "win_root"
            profile_dir = fake_win_root / "profiles/custom"
            (profile_dir / "plugins").mkdir(parents=True)
            (profile_dir / "installer-profile.json").write_text(
                json.dumps({"profile_id": "custom", "display_name_zh": "定制", "display_name_en": "Custom"}),
                encoding="utf-8",
            )
            (profile_dir / "plugins/linux_tool.plugin.json").write_text(
                json.dumps(
                    {
                        "id": "lin.ext",
                        "display_name": "Linux Ext",
                        "version": "1.0.0",
                        "platforms": ["linux"],
                        "components": [
                            {
                                "id": "lin_helper",
                                "name_zh": "Linux助手",
                                "name_en": "Linux Helper",
                                "desc_zh": "desc",
                                "desc_en": "desc",
                                "size_mb": 0.2,
                            }
                        ],
                    }
                ),
                encoding="utf-8",
            )
            (profile_dir / "plugins/win_only.plugin.json").write_text(
                json.dumps(
                    {
                        "id": "win.only",
                        "display_name": "Win Only",
                        "version": "1.0.0",
                        "platforms": ["windows"],
                        "components": [
                            {
                                "id": "win_sandbox",
                                "name_zh": "Win",
                                "name_en": "Win",
                                "desc_zh": "desc",
                                "desc_en": "desc",
                                "size_mb": 1.0,
                            }
                        ],
                    }
                ),
                encoding="utf-8",
            )

            desktop_zip = tmp_path / "codeagent-2.4.0-linux-x64.zip"
            with zipfile.ZipFile(desktop_zip, "w") as zf:
                zf.writestr("bin/codeagent", b"#!/bin/sh\necho core\n")
                zf.writestr("bin/tui/codeagent-tui", b"#!/bin/sh\necho tui\n")

            payload_dir = tmp_path / "payload"
            manifest = self.mod.stage_linux_payload(
                installer_root=fake_win_root,
                profile="custom",
                version="2.4.0",
                desktop_zip=desktop_zip,
                core_bin=None,
                tui_bin=None,
                payload_dir=payload_dir,
            )

            ids = [entry["id"] for entry in manifest["entries"]]
            self.assertEqual(ids, ["core", "lin_helper"])
            self.assertTrue((payload_dir / "components/lin_helper.zip").is_file())
            self.assertFalse((payload_dir / "components/win_sandbox.zip").exists())

            with zipfile.ZipFile(payload_dir / "core.zip", "r") as zf:
                info_core = zf.getinfo("bin/codeagent")
                info_tui = zf.getinfo("bin/tui/codeagent-tui")
                self.assertEqual(stat.S_IMODE(info_core.external_attr >> 16), 0o755)
                self.assertEqual(stat.S_IMODE(info_tui.external_attr >> 16), 0o755)

    def test_build_linux_installer_creates_valid_run_sha_and_install_sh(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            core_bin = tmp_path / "codeagent"
            tui_bin = tmp_path / "codeagent-tui"
            cli_bin = tmp_path / "codeagent-installer-cli"
            out_dir = tmp_path / "dist"
            core_bin.write_bytes(b"ELF_CORE_STUB")
            tui_bin.write_bytes(b"ELF_TUI_STUB")
            cli_bin.write_bytes(b"ELF_CLI_STUB")

            run_path, run_digest, install_sh_path = self.mod.build_linux_installer(
                target_platform="linux-arm64",
                core_bin=core_bin,
                tui_bin=tui_bin,
                cli_bin=cli_bin,
                skip_cargo_build=True,
                version="2.4.0",
                profile="external",
                output_dir=out_dir,
            )

            self.assertEqual(run_path.name, "CodeAgent-Setup-2.4.0-linux-arm64.run")
            self.assertEqual(install_sh_path.name, "install.sh")
            raw = run_path.read_bytes()
            self.assertTrue(raw.startswith(b"#!/bin/sh\n"))

            marker = b"__ARCHIVE_BELOW__\n"
            idx = raw.find(marker)
            self.assertGreater(idx, 0)
            header = raw[: idx + len(marker)]
            self.assertNotIn(b"\r\n", header, ".run header must use pure LF line endings")

            archive_bytes = raw[idx + len(marker) :]
            with tarfile.open(fileobj=io.BytesIO(archive_bytes), mode="r:gz") as tar:
                members = {m.name: m for m in tar.getmembers()}
                self.assertIn("codeagent-installer-cli", members)
                self.assertEqual(members["codeagent-installer-cli"].mode, 0o755)
                self.assertIn("payload/payload-manifest.json", members)
                self.assertIn("payload/core.zip", members)

            sha_file = out_dir / f"{run_path.name}.sha256"
            expected_sha = hashlib.sha256(raw).hexdigest()
            self.assertEqual(run_digest, expected_sha)
            self.assertTrue(sha_file.read_text(encoding="ascii").startswith(f"{expected_sha}  {run_path.name}"))

            sh_bytes = install_sh_path.read_bytes()
            self.assertNotIn(b"\r\n", sh_bytes, "install.sh must use pure LF line endings")
            self.assertIn(b"--write-env-path-to", sh_bytes)

            # Non-external profile names
            fake_root = tmp_path / "win_root"
            (fake_root / "profiles/airgap/plugins").mkdir(parents=True)
            (fake_root / "profiles/airgap/installer-profile.json").write_text(
                json.dumps({"profile_id": "airgap", "display_name_zh": "离线", "display_name_en": "Airgap"}),
                encoding="utf-8",
            )
            run_airgap, _, install_airgap = self.mod.build_linux_installer(
                target_platform="linux-x64",
                core_bin=core_bin,
                tui_bin=tui_bin,
                cli_bin=cli_bin,
                skip_cargo_build=True,
                version="2.4.0",
                profile="airgap",
                output_dir=out_dir / "airgap",
                installer_root=fake_root,
            )
            self.assertEqual(run_airgap.name, "CodeAgent-Setup-2.4.0-airgap-linux-x64.run")
            self.assertEqual(install_airgap.name, "install-airgap.sh")

    def test_ci_artifact_recognition_and_package_desktop_flag(self) -> None:
        if "fcntl" not in sys.modules:
            sys.modules["fcntl"] = types.ModuleType("fcntl")
        for extra_dir in (str(ROOT / ".ci"), str(ROOT / "scripts")):
            if extra_dir not in sys.path:
                sys.path.insert(0, extra_dir)
        spec = importlib.util.spec_from_file_location("wiki_desktop_test_mod", ROOT / ".ci/wiki_desktop.py")
        assert spec and spec.loader
        wiki = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(wiki)

        self.assertTrue(wiki.is_known_installer_artifact("CodeAgent-Setup-2.4.0-linux-x64.run"))
        self.assertTrue(wiki.is_known_installer_artifact("CodeAgent-Setup-2.4.0-airgap-linux-arm64.run"))
        self.assertTrue(wiki.is_known_installer_artifact("CodeAgent-Setup-2.4.0-linux-x64.run.sha256"))
        self.assertTrue(wiki.is_known_installer_artifact("install.sh"))
        self.assertTrue(wiki.is_known_installer_artifact("install-cn-mirror.sh"))
        self.assertFalse(wiki.is_known_installer_artifact("random.run"))
        self.assertFalse(wiki.is_known_installer_artifact("install.ps1"))

        pkg_src = (ROOT / ".ci/package_desktop.py").read_text(encoding="utf-8")
        self.assertIn("--with-linux-installer", pkg_src)
        self.assertIn("build_linux_installer", pkg_src)

    def test_shell_syntax_and_sourced_activation_smoke(self) -> None:
        sh_bin = find_posix_sh()
        if sh_bin is None:
            self.skipTest("No POSIX sh/bash available on this host")

        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            core_bin = tmp_path / "codeagent"
            tui_bin = tmp_path / "codeagent-tui"
            cli_bin = tmp_path / "codeagent-installer-cli"
            out_dir = tmp_path / "dist"
            core_bin.write_bytes(b"core")
            tui_bin.write_bytes(b"tui")
            cli_bin.write_bytes(b"cli")

            run_path, _, install_sh_path = self.mod.build_linux_installer(
                target_platform="linux-x64",
                core_bin=core_bin,
                tui_bin=tui_bin,
                cli_bin=cli_bin,
                skip_cargo_build=True,
                version="2.4.0",
                profile="external",
                output_dir=out_dir,
            )

            raw = run_path.read_bytes()
            header_end = raw.find(b"__ARCHIVE_BELOW__\n")
            header_file = tmp_path / "header_only.sh"
            header_file.write_bytes(raw[:header_end])

            for script in (header_file, install_sh_path):
                res = subprocess.run(
                    [str(sh_bin), "-n", str(script)],
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    errors="replace",
                )
                self.assertEqual(res.returncode, 0, f"sh -n failed for {script}: {res.stderr}")

            # Smoke-test sourced activation (`source ./install.sh`) with a mocked `uname` and mock `.run`
            mock_bin = tmp_path / "mock_bin"
            mock_bin.mkdir()
            uname_mock = mock_bin / "uname"
            uname_mock.write_text("#!/bin/sh\n[ \"$1\" = \"-s\" ] && echo Linux || echo x86_64\n", encoding="utf-8", newline="\n")
            uname_mock.chmod(0o755)

            install_target = tmp_path / "installed_root"
            install_target.mkdir()
            env_sh = install_target / "env.sh"
            env_sh.write_text(
                f"export CLI_INSTALL_DIR='{install_target.as_posix()}'\n"
                f"export PATH='{install_target.as_posix()}/bin':\"$PATH\"\n",
                encoding="utf-8",
                newline="\n",
            )

            mock_run = tmp_path / "mock.run"
            mock_run.write_text(
                "#!/bin/sh\n"
                "marker=''\n"
                "while [ $# -gt 0 ]; do\n"
                "  if [ \"$1\" = '--write-env-path-to' ]; then marker=\"$2\"; shift 2; continue; fi\n"
                "  shift\n"
                "done\n"
                f"printf '%s\\n' '{env_sh.as_posix()}' > \"$marker\"\n",
                encoding="utf-8",
                newline="\n",
            )
            mock_run.chmod(0o755)

            # POSIX sh (e.g. dash on Ubuntu) ignores args after `. <file>`, so test via `set --`
            smoke_cmd = (
                f"export PATH='{mock_bin.as_posix()}':\"$PATH\" && "
                f"set -- --run-file '{mock_run.as_posix()}' --silent && "
                f". '{install_sh_path.as_posix()}' && "
                "printf 'ACTIVATED:%s\\n' \"$CLI_INSTALL_DIR\""
            )
            smoke = subprocess.run(
                [str(sh_bin), "-c", smoke_cmd],
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
            )
            self.assertEqual(smoke.returncode, 0, f"sourced activation failed: {smoke.stderr}\n{smoke.stdout}")
            self.assertIn(f"ACTIVATED:{install_target.as_posix()}", smoke.stdout)

            # Non-sourced `sh install.sh` must propagate non-zero exit codes even under dash
            fail_exec = subprocess.run(
                [str(sh_bin), str(install_sh_path), "--base-url", ""],
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
            )
            self.assertNotEqual(fail_exec.returncode, 0)

            bash_bin = find_bash()
            if bash_bin is not None:
                bash_cmd = (
                    f"export PATH='{mock_bin.as_posix()}':\"$PATH\" && "
                    "unset CLI_INSTALL_DIR && "
                    f". '{install_sh_path.as_posix()}' --run-file '{mock_run.as_posix()}' --silent && "
                    "printf 'ACTIVATED:%s\\n' \"$CLI_INSTALL_DIR\""
                )
                bash_smoke = subprocess.run(
                    [str(bash_bin), "-c", bash_cmd],
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    errors="replace",
                )
                self.assertEqual(
                    bash_smoke.returncode,
                    0,
                    f"bash sourced activation failed: {bash_smoke.stderr}\n{bash_smoke.stdout}",
                )
                self.assertIn(f"ACTIVATED:{install_target.as_posix()}", bash_smoke.stdout)

    def test_concurrent_linux_installer_builds_into_shared_output_dir(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            out_dir = tmp_path / "shared-dist"
            cli_bin = tmp_path / "codeagent-installer-cli"
            cli_bin.write_bytes(b"ELF_CLI_CONCURRENT")

            zips = {}
            for plat in ("linux-x64", "linux-arm64"):
                zpath = tmp_path / f"codeagent-2.4.0-{plat}.zip"
                with zipfile.ZipFile(zpath, "w") as zf:
                    zf.writestr("bin/codeagent", f"core-{plat}".encode())
                    zf.writestr("bin/tui/codeagent-tui", f"tui-{plat}".encode())
                    zf.writestr("release.json", json.dumps({"version": "2.4.0"}))
                zips[plat] = zpath

            def build_one(plat: str):
                return self.mod.build_linux_installer(
                    target_platform=plat,
                    desktop_zip=zips[plat],
                    cli_bin=cli_bin,
                    skip_cargo_build=True,
                    profile="external",
                    output_dir=out_dir,
                )

            with ThreadPoolExecutor(max_workers=2) as pool:
                results = dict(zip(("linux-x64", "linux-arm64"), pool.map(build_one, ("linux-x64", "linux-arm64"))))

            for plat, (run_path, digest, install_sh) in results.items():
                self.assertTrue(run_path.is_file(), plat)
                self.assertEqual(hashlib.sha256(run_path.read_bytes()).hexdigest(), digest)
                sha_text = (out_dir / f"{run_path.name}.sha256").read_text(encoding="ascii")
                self.assertEqual(sha_text, f"{digest}  {run_path.name}\n")
                self.assertTrue(install_sh.is_file())

            leftover_tmps = [p.name for p in out_dir.iterdir() if p.name.endswith(".tmp")]
            self.assertEqual(leftover_tmps, [])


class BundledRipgrepInstallerTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.mod = load_linux_builder()

    def test_stage_linux_payload_keeps_the_ripgrep_shipped_in_the_desktop_zip(self) -> None:
        # The installer copies every desktop-zip member next to the product and
        # records bin/ members as executable, which the vendored ripgrep needs.
        sys.path.insert(0, str(ROOT / "scripts"))
        import release_assets

        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            fake_root = tmp_path / "root"
            profile_dir = fake_root / "profiles/custom"
            (profile_dir / "plugins").mkdir(parents=True)
            (profile_dir / "installer-profile.json").write_text(json.dumps({"profile_id": "custom"}), encoding="utf-8")
            ripgrep = release_assets.vendored_ripgrep("x86_64-unknown-linux-gnu")
            self.assertIsNotNone(ripgrep)
            desktop_zip = tmp_path / "codeagent-2.4.0-linux-x64.zip"
            with zipfile.ZipFile(desktop_zip, "w") as zf:
                zf.writestr("bin/codeagent", b"#!/bin/sh\necho core\n")
                zf.writestr("bin/tui/codeagent-tui", b"#!/bin/sh\necho tui\n")
                zf.writestr("bin/rg", ripgrep)

            payload_dir = tmp_path / "payload"
            self.mod.stage_linux_payload(
                installer_root=fake_root,
                profile="custom",
                version="2.4.0",
                desktop_zip=desktop_zip,
                core_bin=None,
                tui_bin=None,
                payload_dir=payload_dir,
            )

            with zipfile.ZipFile(payload_dir / "core.zip", "r") as zf:
                info = zf.getinfo("bin/rg")
                self.assertEqual(zf.read("bin/rg"), ripgrep)
                self.assertEqual(stat.S_IMODE(info.external_attr >> 16), 0o755)


if __name__ == "__main__":
    unittest.main()
