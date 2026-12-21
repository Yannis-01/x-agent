#!/usr/bin/env python3
"""Unified PR & Release desktop ZIP builder (Core + cached TUI), aligned with .ci/wiki_desktop.py."""

from __future__ import annotations

import argparse
import os
from pathlib import Path
import sys
import tomllib

CI_DIR = Path(__file__).resolve().parent
CORE = Path.cwd().resolve()
_SCRIPTS_DIR = (CORE / "scripts") if (CORE / "scripts").is_dir() else (CI_DIR.parent / "scripts")
for _extra_path in (str(CI_DIR), str(_SCRIPTS_DIR)):
    if _extra_path not in sys.path:
        sys.path.insert(0, _extra_path)

from desktop_common import (  # noqa: E402
    TARGETS,
    collect_sidecar_assets,
    compile_product,
    core_build_environment,
    get_or_build_tui as _common_get_or_build_tui,
    load_installer_builder,
    package_desktop_zip,
    resolve_build_instant,
    resolve_product_version,
)
from release_assets import ReleaseError  # noqa: E402
from release_build import TARGET_PACKAGES, command_output, source_state  # noqa: E402


def get_or_build_tui(
    tui_dir: Path,
    tui_sha: str,
    target: str,
    backend: tuple[str, ...],
    tui_toolchain: str,
    bin_cache_root: Path,
    target_root: Path,
    *,
    tui_rustc: str | None = None,
    tui_env: dict[str, str] | None = None,
) -> Path:
    if tui_rustc is None:
        tui_rustc = command_output("rustc", f"+{tui_toolchain}", "-vV", workspace=tui_dir).strip()
    return _common_get_or_build_tui(
        tui_dir,
        tui_sha,
        target,
        backend,
        tui_toolchain,
        tui_rustc,
        bin_cache_root,
        target_root / "tui" / target,
        tui_env,
        compile_fn=compile_product,
    )


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--platform", choices=sorted(TARGETS), required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument(
        "--with-windows-installer",
        action="store_true",
        help="Also cross-compile CodeAgent-Setup-<version>-x64.exe from the Windows desktop ZIP",
    )
    parser.add_argument(
        "--with-linux-installer",
        action="store_true",
        help="Also build CodeAgent-Setup-<version>-linux-{x64,arm64}.run and install.sh from the Linux desktop ZIP",
    )
    parser.add_argument(
        "--installer-profile",
        default=os.environ.get("CODEAGENT_INSTALLER_PROFILE", "external"),
        help="Installer profile directory name under packaging/windows-installer/profiles/",
    )
    args = parser.parse_args()

    tui_dir = Path(os.environ.get("CI_TUI_DIR") or "").resolve()
    tui_sha = os.environ.get("CI_TUI_SHA", "").strip()
    bin_cache = Path(os.environ.get("CI_TUI_BIN_CACHE") or (CORE / "tmp/ci/tui-bin-cache")).resolve()
    if not tui_dir.is_dir() or not (tui_dir / "Cargo.toml").is_file() or len(tui_sha) != 40:
        sys.exit("Missing mounted TUI source (CI_TUI_DIR / CI_TUI_SHA); ensure tui.ref is configured in .ci/ci.yml")

    sidecar_dir = Path(os.environ.get("CI_SIDECAR_DIR") or "").resolve() if os.environ.get("CI_SIDECAR_DIR") else None
    if sidecar_dir and (not sidecar_dir.is_dir() or not (sidecar_dir / "ts-runtime/packages/core/package.json").is_file()):
        sys.exit("Invalid AgentPluginHost source (CI_SIDECAR_DIR); expected ts-runtime/packages/core/package.json")

    event = os.environ.get("CI_EVENT", "manual")
    head_sha, dirty = source_state(CORE)
    is_pr = event == "merge_request"
    if not is_pr and dirty:
        sys.exit("Non-PR release build requires a clean Git checkout")

    try:
        core_sha = os.environ.get("CI_HEAD_SHA") or head_sha
        version = resolve_product_version(CORE)
        tui_toolchain = tomllib.loads((tui_dir / "rust-toolchain.toml").read_text(encoding="utf-8"))["toolchain"]["channel"]
        compiler = command_output("rustc", "+stable", "--version").strip()
        tui_rustc = command_output("rustc", f"+{tui_toolchain}", "-vV", workspace=tui_dir).strip()
        instant = resolve_build_instant(CORE, tui_dir, env=os.environ, run_cmd=command_output)

        target, backend = TARGETS[args.platform]
        target_root = Path(os.environ.get("CARGO_TARGET_DIR", "target")).resolve() / "desktop-zip"
        core_env = core_build_environment(version, core_sha, instant, is_pr=is_pr)
        core_bin = compile_product(
            CORE, "stable", backend, target, TARGET_PACKAGES, core_env, target_root / "core" / args.platform
        )
        tui_bin = get_or_build_tui(
            tui_dir, tui_sha, target, backend, tui_toolchain, bin_cache, target_root, tui_rustc=tui_rustc
        )

        sidecar_assets = None
        if sidecar_dir:
            sidecar_assets = collect_sidecar_assets(sidecar_dir)
        else:
            print("[sidecar] CI_SIDECAR_DIR not set; skipping sidecar resources", flush=True)

        zip_path = args.output / f"codeagent-{version}-{args.platform}.zip"
        package_desktop_zip(
            zip_path,
            target=target,
            core_bin=core_bin["codeagent"],
            tui_bin=tui_bin,
            sidecar_assets=sidecar_assets,
            version=version,
            core_sha=core_sha,
            tui_sha=tui_sha,
            compiler=compiler,
            instant=instant,
            source_dirty=bool(dirty),
            sidecar_sha=(os.environ.get("CI_SIDECAR_SHA") or "").strip() or None,
        )

        if args.with_windows_installer and args.platform == "windows-x64":
            win_mod = load_installer_builder(
                "codeagent_win_installer_build",
                CORE / "packaging/windows-installer/scripts/build_installer.py",
            )
            win_mod.build_windows_installer(
                desktop_zip=zip_path,
                version=version,
                profile=args.installer_profile,
                output_dir=args.output,
                target_dir=target_root / "installer",
                toolchain="stable",
            )

        if args.with_linux_installer and args.platform in ("linux-x64", "linux-arm64"):
            linux_mod = load_installer_builder(
                "codeagent_linux_installer_build",
                CORE / "packaging/linux-installer/scripts/build_installer.py",
            )
            linux_mod.build_linux_installer(
                target_platform=args.platform,
                desktop_zip=zip_path,
                version=version,
                profile=args.installer_profile,
                output_dir=args.output,
                target_dir=target_root / "installer",
                toolchain="stable",
            )
    except ReleaseError as err:
        sys.exit(str(err))


if __name__ == "__main__":
    main()
