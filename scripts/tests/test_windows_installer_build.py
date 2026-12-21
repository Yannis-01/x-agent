"""Unit tests for cross-platform Windows installer packaging (`build_installer.py`)."""

from __future__ import annotations

import hashlib
import importlib.util
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
import zipfile

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "packaging/windows-installer/scripts/build_installer.py"
SPEC = importlib.util.spec_from_file_location("build_installer", SCRIPT)
MOD = importlib.util.module_from_spec(SPEC)
assert SPEC and SPEC.loader
SPEC.loader.exec_module(MOD)


class WindowsInstallerCrossBuildTests(unittest.TestCase):
    def test_vi_product_version_handles_semver_prerelease_and_calendar(self):
        self.assertEqual(MOD.vi_product_version("2.4.0"), "2.4.0.0")
        self.assertEqual(MOD.vi_product_version("v2.4.0-alpha.1"), "2.4.0.0")
        self.assertEqual(MOD.vi_product_version("2.2026.12.13"), "2.2026.12.13")
        self.assertEqual(MOD.vi_product_version("1.2.3+build.9"), "1.2.3.0")

    def test_linux_cross_compile_spec_uses_cargo_xwin_and_detects_versioned_llvm_rc(self):
        def fake_which(name: str) -> str | None:
            return "/usr/bin/llvm-rc-18" if name == "llvm-rc-18" else None

        cmd, env, rel_out = MOD.cargo_build_spec(
            host_is_windows=False,
            target="x86_64-pc-windows-msvc",
            toolchain="stable",
            locked=True,
            offline=False,
            env={"PATH": "/usr/bin"},
            target_dir=Path("/tmp/ci-cache/windows-installer"),
            which=fake_which,
        )
        self.assertEqual(
            cmd,
            [
                "cargo",
                "+stable",
                "xwin",
                "build",
                "--release",
                "--target",
                "x86_64-pc-windows-msvc",
                "--locked",
                "-p",
                "codeagent-installer-app",
            ],
        )
        self.assertEqual(env["XWIN_ARCH"], "x86_64")
        self.assertEqual(env["RC_x86_64_pc_windows_msvc"], "/usr/bin/llvm-rc-18")
        self.assertEqual(rel_out, Path("x86_64-pc-windows-msvc/release"))

    def test_windows_native_build_spec_does_not_invoke_xwin(self):
        cmd, env, rel_out = MOD.cargo_build_spec(
            host_is_windows=True,
            target="x86_64-pc-windows-msvc",
            toolchain=None,
            locked=True,
            env={"PATH": "C:\\Windows"},
        )
        self.assertNotIn("xwin", cmd)
        self.assertEqual(cmd[:3], ["cargo", "build", "--release"])
        self.assertEqual(rel_out, Path("release"))
        self.assertNotIn("RC_x86_64_pc_windows_msvc", env)

    def test_stage_payload_consumes_desktop_zip_with_sidecar_and_direct_tui(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            desktop_zip = root / "codeagent-2.4.0-windows-x64.zip"
            with zipfile.ZipFile(desktop_zip, "w") as zf:
                zf.writestr("bin/codeagent.exe", b"MZcore")
                zf.writestr("bin/tui/codeagent-tui.exe", b"MZrealtui")
                zf.writestr("resources/sidecar/core/src/main.ts", b"export {};\n")
                zf.writestr("release.json", json.dumps({"version": "2.4.0"}))

            payload_dir = root / "payload"
            inst_root = ROOT / "packaging/windows-installer"

            manifest = MOD.stage_payload(
                installer_root=inst_root,
                payload_dir=payload_dir,
                version="2.4.0",
                profile="external",
                profile_dir=inst_root / "profiles/external",
                desktop_zip=desktop_zip,
                core_bin=None,
                tui_bin=None,
            )

            self.assertEqual(manifest["version"], "2.4.0")
            self.assertEqual([entry["id"] for entry in manifest["entries"]], ["core"])
            self.assertTrue((payload_dir / "payload-manifest.json").is_file())
            self.assertTrue((payload_dir / "installer-profile.json").is_file())

            with zipfile.ZipFile(payload_dir / "core.zip", "r") as core_zf:
                names = set(core_zf.namelist())
                self.assertIn("bin/codeagent.exe", names)
                self.assertIn("bin/tui/codeagent-tui.exe", names)
                self.assertNotIn("bin/tui/codeagent-tui-bin.exe", names)
                self.assertIn("resources/sidecar/core/src/main.ts", names)
                self.assertIn("release.json", names)
                self.assertEqual(core_zf.read("bin/tui/codeagent-tui.exe"), b"MZrealtui")

    def test_stage_payload_with_wrsb_bin_verifies_checksum_and_stages_sandbox(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            desktop_zip = root / "codeagent-2.4.0-windows-x64.zip"
            with zipfile.ZipFile(desktop_zip, "w") as zf:
                zf.writestr("bin/codeagent.exe", b"MZcore")
                zf.writestr("bin/tui/codeagent-tui.exe", b"MZrealtui")

            wrsb_dir = root / "sandbox"
            wrsb_dir.mkdir()
            wrsb_exe = wrsb_dir / "wrsb.exe"
            wrsb_bytes = b"MZwrsb-binary"
            wrsb_exe.write_bytes(wrsb_bytes)
            (wrsb_dir / "LICENSE").write_text("Apache-2.0\n", encoding="utf-8")
            digest = hashlib.sha256(wrsb_bytes).hexdigest()
            (wrsb_dir / "SHA256SUMS").write_text(f"{digest}  wrsb.exe\n", encoding="utf-8")

            inst_root = ROOT / "packaging/windows-installer"
            payload_dir = root / "payload"
            manifest = MOD.stage_payload(
                installer_root=inst_root,
                payload_dir=payload_dir,
                version="2.4.0",
                profile="external",
                profile_dir=inst_root / "profiles/external",
                desktop_zip=desktop_zip,
                core_bin=None,
                tui_bin=None,
                wrsb_bin=wrsb_exe,
                require_sandbox=True,
            )

            self.assertEqual([entry["id"] for entry in manifest["entries"]], ["core", "sandbox"])
            with zipfile.ZipFile(payload_dir / "components/sandbox.zip", "r") as sbx_zf:
                names = set(sbx_zf.namelist())
                self.assertIn("wrsb.exe", names)
                self.assertIn("LICENSE", names)
                self.assertEqual(sbx_zf.read("wrsb.exe"), wrsb_bytes)

            prev_env = os.environ.pop("WRSB_BIN", None)
            try:
                with self.assertRaises(MOD.InstallerBuildError):
                    MOD.stage_payload(
                        installer_root=inst_root,
                        payload_dir=root / "payload-missing-sbx",
                        version="2.4.0",
                        profile="external",
                        profile_dir=inst_root / "profiles/external",
                        desktop_zip=desktop_zip,
                        core_bin=None,
                        tui_bin=None,
                        wrsb_bin=None,
                        require_sandbox=True,
                    )
            finally:
                if prev_env is not None:
                    os.environ["WRSB_BIN"] = prev_env

    def test_build_offline_ui_passes_csp_and_offline_checks(self):
        dist_dir = MOD.build_offline_ui(ROOT / "packaging/windows-installer")
        self.assertTrue((dist_dir / "index.html").is_file())
        self.assertTrue((dist_dir / "app.js").is_file())
        self.assertTrue((dist_dir / "styles/app.css").is_file())

    def test_stage_payload_streams_custom_default_yaml_and_rejects_zip_slip(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            desktop_zip = root / "codeagent-2.4.0-windows-x64.zip"
            custom_cfg = b'mode: custom\nversion: "2.4.0"\n'
            with zipfile.ZipFile(desktop_zip, "w") as zf:
                zf.writestr("bin/codeagent.exe", b"MZcore-bytes")
                zf.writestr("bin/tui/codeagent-tui.exe", b"MZtui-bytes")
                zf.writestr("config/default.yaml", custom_cfg)

            inst_root = ROOT / "packaging/windows-installer"
            payload_dir = root / "payload"
            manifest = MOD.stage_payload(
                installer_root=inst_root,
                payload_dir=payload_dir,
                version="2.4.0",
                profile="external",
                profile_dir=inst_root / "profiles/external",
                desktop_zip=desktop_zip,
                core_bin=None,
                tui_bin=None,
            )
            core_entry = manifest["entries"][0]
            with zipfile.ZipFile(payload_dir / "core.zip", "r") as core_zf:
                self.assertEqual(core_zf.read("config/default.yaml"), custom_cfg)
                self.assertIn("codeagent.ico", core_zf.namelist())
                actual_unpacked = sum(i.file_size for i in core_zf.infolist() if not i.is_dir())
            self.assertEqual(core_entry["unpacked_bytes"], actual_unpacked)

            unsafe_zip = root / "unsafe.zip"
            with zipfile.ZipFile(unsafe_zip, "w") as zf:
                zf.writestr("bin/codeagent.exe", b"MZ")
                zf.writestr("bin/tui/codeagent-tui.exe", b"MZ")
                zf.writestr("../escape.dll", b"bad")

            with self.assertRaises(MOD.InstallerBuildError):
                MOD.stage_payload(
                    installer_root=inst_root,
                    payload_dir=root / "payload-unsafe",
                    version="2.4.0",
                    profile="external",
                    profile_dir=inst_root / "profiles/external",
                    desktop_zip=unsafe_zip,
                    core_bin=None,
                    tui_bin=None,
                )


class BundledRipgrepInstallerTests(unittest.TestCase):
    def test_stage_payload_keeps_the_ripgrep_shipped_in_the_desktop_zip(self):
        # The installer copies every desktop-zip member next to the product, so
        # the ripgrep that Glob and Grep run must survive that copy unchanged.
        sys.path.insert(0, str(ROOT / "scripts"))
        import release_assets

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            target = "x86_64-pc-windows-msvc"
            ripgrep = release_assets.vendored_ripgrep(target)
            self.assertIsNotNone(ripgrep)
            desktop_zip = root / "codeagent-2.4.0-windows-x64.zip"
            with zipfile.ZipFile(desktop_zip, "w") as zf:
                zf.writestr("bin/codeagent.exe", b"MZcore")
                zf.writestr("bin/tui/codeagent-tui.exe", b"MZrealtui")
                zf.writestr("bin/rg.exe", ripgrep)

            payload_dir = root / "payload"
            MOD.stage_payload(
                installer_root=ROOT / "packaging/windows-installer",
                payload_dir=payload_dir,
                version="2.4.0",
                profile="external",
                profile_dir=ROOT / "packaging/windows-installer/profiles/external",
                desktop_zip=desktop_zip,
                core_bin=None,
                tui_bin=None,
            )

            with zipfile.ZipFile(payload_dir / "core.zip", "r") as core_zf:
                self.assertEqual(core_zf.read("bin/rg.exe"), ripgrep)
                self.assertEqual(core_zf.read("bin/codeagent.exe"), b"MZcore")


if __name__ == "__main__":
    unittest.main()
