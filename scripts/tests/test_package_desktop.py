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


class DesktopPackageTests(unittest.TestCase):
    def test_every_desktop_platform_zip_carries_its_own_ripgrep(self):
        import tempfile
        import zipfile

        import desktop_common
        import release_assets

        for platform, (target, _) in sorted(desktop.TARGETS.items()):
            with self.subTest(platform=platform), tempfile.TemporaryDirectory() as root:
                core_bin = Path(root) / "codeagent.bin"
                tui_bin = Path(root) / "codeagent-tui.bin"
                core_bin.write_bytes(b"core")
                tui_bin.write_bytes(b"tui")
                output = Path(root) / f"codeagent-1.0.0-{platform}.zip"
                desktop_common.package_desktop_zip(
                    output,
                    target=target,
                    core_bin=core_bin,
                    tui_bin=tui_bin,
                    sidecar_assets=None,
                    version="1.0.0",
                    core_sha="a" * 40,
                    tui_sha="b" * 40,
                    compiler="rustc 1.100.0",
                    instant="2026-01-01T00:00:00Z",
                )
                entry, body = release_assets.tui_executable_names(target)
                ripgrep = release_assets.ripgrep_name(target)
                with zipfile.ZipFile(output) as bundle:
                    # The installers copy every member next to the product.
                    self.assertEqual(bundle.read(ripgrep), release_assets.vendored_ripgrep(target))
                    self.assertEqual(bundle.read(entry), b"core")
                    self.assertEqual(bundle.read(body), b"tui")
                # A package carrying ripgrep must still pass the release checks.
                release_assets.inspect_archive(output)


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

    def test_tui_cache_key_includes_rustc_fingerprint_and_strips_rustup_toolchain(self):
        import tempfile
        import desktop_common

        calls = []
        with tempfile.TemporaryDirectory() as root_str:
            root = Path(root_str)
            built = root / "built-tui"
            built.write_bytes(b"ELF_TUI_SHARED_CACHE")
            bin_cache = root / "bin-cache"
            target_root = root / "target-root"

            def fake_compile(workspace, toolchain, backend, target, packages, env, cache):
                calls.append((toolchain, target, env.get("RUSTUP_TOOLCHAIN"), cache))
                return {"codeagent-tui": built}

            rustc_v1 = "rustc 1.100.1 (aaa)\nhost: x86_64-unknown-linux-gnu"
            rustc_v2 = "rustc 1.100.1 (bbb)\nhost: x86_64-unknown-linux-gnu"
            sha = "c" * 40
            target = "x86_64-unknown-linux-gnu"

            with (
                patch.object(desktop, "compile_product", side_effect=fake_compile),
                patch.dict(os.environ, {"RUSTUP_TOOLCHAIN": "nightly"}, clear=False),
            ):
                p1 = desktop.get_or_build_tui(
                    root, sha, target, ("zigbuild",), "1.100.1", bin_cache, target_root, tui_rustc=rustc_v1
                )
                p2 = desktop.get_or_build_tui(
                    root, sha, target, ("zigbuild",), "1.100.1", bin_cache, target_root, tui_rustc=rustc_v1
                )
                p3 = desktop.get_or_build_tui(
                    root, sha, target, ("zigbuild",), "1.100.1", bin_cache, target_root, tui_rustc=rustc_v2
                )

            self.assertEqual(p1, p2)
            self.assertNotEqual(p1, p3)
            self.assertEqual(
                p1,
                desktop_common.tui_cache_binary_path(bin_cache, sha, target, "1.100.1", rustc_v1),
            )
            self.assertEqual(len(calls), 2)
            self.assertIsNone(calls[0][2])

    def test_resolve_build_instant_honors_source_date_epoch(self):
        import desktop_common

        def fail_cmd(*_args, **_kwargs):
            raise AssertionError("git should not run when SOURCE_DATE_EPOCH is set")

        instant = desktop_common.resolve_build_instant(
            Path("."), env={"SOURCE_DATE_EPOCH": "1765000000"}, run_cmd=fail_cmd
        )
        self.assertEqual(instant, "2025-12-06T05:46:40Z")

    def test_arm64_cross_check_zig_toolchain_fallback_is_configured_and_executable(self):
        import tomllib

        repo_root = Path(__file__).resolve().parents[2]
        cargo_cfg = tomllib.loads((repo_root / ".cargo/config.toml").read_text(encoding="utf-8"))
        env_table = cargo_cfg.get("env", {})
        expected = {
            "CC_aarch64_unknown_linux_gnu": ".ci/zig-toolchain/aarch64-linux-gnu-cc",
            "CXX_aarch64_unknown_linux_gnu": ".ci/zig-toolchain/aarch64-linux-gnu-c++",
            "AR_aarch64_unknown_linux_gnu": ".ci/zig-toolchain/aarch64-linux-gnu-ar",
            "RANLIB_aarch64_unknown_linux_gnu": ".ci/zig-toolchain/aarch64-linux-gnu-ranlib",
        }
        for key, rel_script in expected.items():
            entry = env_table.get(key)
            self.assertIsInstance(entry, dict, msg=f"missing [env].{key}")
            self.assertEqual(entry.get("value"), rel_script)
            self.assertIs(entry.get("relative"), True)
            self.assertFalse(entry.get("force", False), msg=f"{key} must not override cargo-zigbuild env")
            script = repo_root / rel_script
            self.assertTrue(script.is_file(), msg=f"missing wrapper {script}")
            raw = script.read_bytes()
            self.assertNotIn(b"\r", raw, msg=f"CRLF found in {rel_script}")
            self.assertTrue(raw.startswith(b"#!/bin/sh\n"))
            self.assertIn(b"unset RUSTC_WRAPPER", raw)
            if os.name != "nt":
                self.assertTrue(os.access(script, os.X_OK), msg=f"{rel_script} is not executable")

        gitattributes = (repo_root / ".gitattributes").read_text(encoding="utf-8")
        self.assertIn("/.ci/zig-toolchain/* text eol=lf", gitattributes)



FAKE_CARGO = r"""
import json, os, sys
from pathlib import Path
counter = Path(os.environ["FAKE_CARGO_COUNTER"])
attempt = int(counter.read_text()) + 1 if counter.exists() else 1
counter.write_text(str(attempt))
if attempt <= int(os.environ["FAKE_CARGO_RACES"]):
    sys.stderr.write("Error: Failed to setup clang-cl symlink\n")
    sys.stderr.write("    failed to remove file `clang-cl`: No such file or directory (os error 2)\n")
    sys.exit(1)
if os.environ.get("FAKE_CARGO_FAIL"):
    sys.stderr.write("error[E0425]: cannot find value\n")
    print(json.dumps({"reason": "build-finished", "success": False}))
    sys.exit(101)
exe = os.path.abspath("codeagent.exe")
print(json.dumps({"reason": "compiler-artifact", "executable": exe,
                  "package_id": "path+file:///w/core#codeagent-core@1.0.0",
                  "target": {"name": "codeagent", "kind": ["bin"]}}))
print(json.dumps({"reason": "build-finished", "success": True}))
"""


class XwinSetupRaceRetryTests(unittest.TestCase):
    """Parallel cargo-xwin tracks race on the shared clang-cl symlink; compile_product retries it."""

    def run_compile(self, races, *, backend=("xwin", "build"), fail=False):
        import tempfile

        common = sys.modules[desktop.compile_product.__module__]
        real_popen = common.subprocess.Popen
        with tempfile.TemporaryDirectory() as root:
            workdir = Path(root)
            env = {**os.environ, "FAKE_CARGO_COUNTER": str(workdir / "count"), "FAKE_CARGO_RACES": str(races)}
            if fail:
                env["FAKE_CARGO_FAIL"] = "1"

            def fake_popen(command, **kwargs):
                return real_popen([sys.executable, "-c", FAKE_CARGO], **kwargs)

            with (
                patch.object(common.subprocess, "Popen", side_effect=fake_popen),
                patch.object(common.time, "sleep") as sleep,
            ):
                try:
                    result = common.compile_product(
                        workdir, "stable", backend, "x86_64-pc-windows-msvc",
                        {"codeagent": "codeagent-core"}, env, workdir / "target",
                    )
                    error = None
                except common.ReleaseError as exc:
                    result, error = None, exc
            attempts = int((workdir / "count").read_text())
        return result, error, attempts, sleep.call_count

    def test_retries_xwin_symlink_race_until_success(self):
        result, error, attempts, sleeps = self.run_compile(races=2)
        self.assertIsNone(error)
        self.assertEqual(list(result), ["codeagent"])
        self.assertEqual((attempts, sleeps), (3, 2))

    def test_gives_up_after_bounded_attempts(self):
        common = sys.modules[desktop.compile_product.__module__]
        _, error, attempts, _ = self.run_compile(races=99)
        self.assertIsInstance(error, common.XwinSetupRace)
        self.assertEqual(attempts, common.XWIN_SETUP_ATTEMPTS)

    def test_real_compile_errors_are_not_retried(self):
        common = sys.modules[desktop.compile_product.__module__]
        _, error, attempts, sleeps = self.run_compile(races=0, fail=True)
        self.assertIsInstance(error, common.ReleaseError)
        self.assertNotIsInstance(error, common.XwinSetupRace)
        self.assertEqual((attempts, sleeps), (1, 0))

    def test_non_xwin_backends_never_retry(self):
        common = sys.modules[desktop.compile_product.__module__]
        _, error, attempts, sleeps = self.run_compile(races=1, backend=("zigbuild",))
        self.assertIsInstance(error, common.XwinSetupRace)
        self.assertEqual((attempts, sleeps), (1, 0))


if __name__ == "__main__":
    unittest.main()
