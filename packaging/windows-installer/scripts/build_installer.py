#!/usr/bin/env python3
"""Cross-platform Windows graphical installer builder (NSIS + Tauri v2).

Supports both:
- Linux CI cross-compilation (`cargo xwin build --target x86_64-pc-windows-msvc` + `llvm-rc` + Linux `makensis`)
- Native Windows builds (`cargo build` + `makensis.exe`)

Consumes an already-built `codeagent-<version>-windows-x64.zip` (avoiding duplicate Core/TUI
compilation in CI) or explicit `--core-bin` / `--tui-bin` paths, streams verified payload ZIPs
into an isolated temporary directory without unpacking `desktop_zip` to disk, and compiles
`CodeAgent-Setup-<version>[-<profile>]-x64.exe`.
"""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

INSTALLER_ROOT = Path(__file__).resolve().parents[1]
_SHARED_SCRIPTS_DIR = str(INSTALLER_ROOT / "scripts")
if _SHARED_SCRIPTS_DIR not in sys.path:
    sys.path.insert(0, _SHARED_SCRIPTS_DIR)

from installer_common import (  # noqa: E402
    atomic_write_text,
    default_core_version as _common_default_core_version,
    detect_core_root as _common_detect_core_root,
    dir_size_bytes,
    find_latest_desktop_zip,
    read_version_from_desktop_zip,
    sha256_file,
    stage_core_archive,
    stage_profile_components,
    write_zip_from_directory,
    zip_unpacked_bytes,
)

WINDOWS_TARGET = "x86_64-pc-windows-msvc"
LLVM_RC_CANDIDATES = (
    "llvm-rc",
    "llvm-rc-20",
    "llvm-rc-19",
    "llvm-rc-18",
    "llvm-rc-17",
    "llvm-rc-16",
    "llvm-rc-15",
)
URL_PATTERN = re.compile(r"https?://", re.IGNORECASE)
INLINE_HANDLER_PATTERN = re.compile(r"\b(?:onclick|onchange)=", re.IGNORECASE)


class InstallerBuildError(RuntimeError):
    """Raised when cross-compiling or packaging the Windows installer fails."""


def normalize_nsis_host_path(path: Path) -> str:
    """Return a host-native path string accepted by `makensis` (`/` on Linux, `\\` on Windows)."""
    return str(path.resolve())


def vi_product_version(version: str) -> str:
    """Map semver/prerelease/calendar versions to Windows 4-part PE `VIProductVersion`."""
    cleaned = version.strip().lstrip("vV")
    core_part = re.split(r"[-+]", cleaned, maxsplit=1)[0]
    nums: list[int] = []
    for piece in core_part.split("."):
        if piece.isdigit():
            nums.append(min(int(piece), 65535))
        else:
            break
    while len(nums) < 4:
        nums.append(0)
    return ".".join(str(n) for n in nums[:4])


def detect_core_root(installer_root: Path = INSTALLER_ROOT) -> Path | None:
    return _common_detect_core_root(installer_root)


def default_core_version(installer_root: Path = INSTALLER_ROOT) -> str:
    return _common_default_core_version(installer_root)


def find_desktop_zip(zip_dir: Path) -> Path:
    return find_latest_desktop_zip(zip_dir, "windows-x64", InstallerBuildError)


def find_makensis(installer_root: Path = INSTALLER_ROOT) -> Path:
    env_override = os.environ.get("MAKENSIS")
    if env_override and Path(env_override).is_file():
        return Path(env_override)
    which = shutil.which("makensis")
    if which:
        return Path(which)
    candidates = [
        installer_root / ".tools/nsis/makensis.exe",
        Path(r"C:\Program Files (x86)\NSIS\makensis.exe"),
        Path(r"C:\Program Files\NSIS\makensis.exe"),
    ]
    local_app_data = os.environ.get("LOCALAPPDATA")
    if local_app_data:
        candidates.append(Path(local_app_data) / "Programs/NSIS/makensis.exe")
    for candidate in candidates:
        if candidate.is_file():
            return candidate
    raise InstallerBuildError(
        "makensis not found. Install NSIS (`apt-get install -y nsis` on Linux, "
        "or `winget install NSIS.NSIS` on Windows) or set MAKENSIS."
    )


def detect_llvm_rc(env: dict[str, str], *, which=shutil.which) -> str | None:
    """Find an `llvm-rc` executable for `embed-resource` when cross-compiling on Unix."""
    for key in ("RC_x86_64_pc_windows_msvc", "RC"):
        val = env.get(key, "").strip()
        if val:
            return val
    for candidate in LLVM_RC_CANDIDATES:
        found = which(candidate)
        if found:
            return found
    return None


def cargo_build_spec(
    *,
    host_is_windows: bool,
    target: str = WINDOWS_TARGET,
    toolchain: str | None = "stable",
    locked: bool = True,
    offline: bool = False,
    packages: tuple[str, ...] = ("codeagent-installer-app",),
    env: dict[str, str] | None = None,
    target_dir: Path | None = None,
    which=shutil.which,
) -> tuple[list[str], dict[str, str], Path]:
    """Construct the Cargo command, environment, and relative output directory."""
    run_env = dict(os.environ if env is None else env)
    cmd = ["cargo"]
    if toolchain:
        cmd.append(f"+{toolchain}")

    if host_is_windows:
        cmd.extend(["build", "--release"])
        if target and target != WINDOWS_TARGET:
            cmd.extend(["--target", target])
            rel_out = Path(target) / "release"
        else:
            rel_out = Path("release")
    else:
        cmd.extend(["xwin", "build", "--release", "--target", target])
        run_env.setdefault("XWIN_ARCH", "x86_64")
        rc = detect_llvm_rc(run_env, which=which)
        if rc:
            run_env["RC_x86_64_pc_windows_msvc"] = rc
        rel_out = Path(target) / "release"

    if locked:
        cmd.append("--locked")
    if offline:
        cmd.append("--offline")
    for pkg in packages:
        cmd.extend(["-p", pkg])

    if target_dir is not None:
        run_env["CARGO_TARGET_DIR"] = str(target_dir.resolve())

    return cmd, run_env, rel_out


def verify_offline_ui(dist_dir: Path) -> None:
    """Enforce zero external HTTP(S) URLs and zero inline onclick/onchange handlers."""
    for file_path in sorted(dist_dir.rglob("*")):
        if not file_path.is_file():
            continue
        ext = file_path.suffix.lower()
        if ext not in {".html", ".js", ".css"}:
            continue
        text = file_path.read_text(encoding="utf-8")
        for lineno, line in enumerate(text.splitlines(), 1):
            if URL_PATTERN.search(line) and "tailwindcss.com" not in line:
                raise InstallerBuildError(
                    f"Offline frontend check failed: external URL in {file_path}:{lineno}: {line.strip()}"
                )
            if ext in {".html", ".js"} and INLINE_HANDLER_PATTERN.search(line):
                raise InstallerBuildError(
                    f"CSP check failed: inline handler in {file_path}:{lineno}: {line.strip()}"
                )


def build_offline_ui(installer_root: Path = INSTALLER_ROOT, *, allow_npm_install: bool = False) -> Path:
    """Build `ui/dist` using Tailwind CSS if available, or the checked-in precompiled CSS fallback."""
    ui_root = installer_root / "ui"
    src_dir = ui_root / "src"
    dist_dir = ui_root / "dist"
    if dist_dir.exists():
        shutil.rmtree(dist_dir)
    (dist_dir / "styles").mkdir(parents=True, exist_ok=True)
    (dist_dir / "assets").mkdir(parents=True, exist_ok=True)

    npx = shutil.which("npx")
    npm = shutil.which("npm")
    has_tailwind = (ui_root / "node_modules/tailwindcss").is_dir()
    if not has_tailwind and allow_npm_install and npm:
        print("[ui] Installing local Tailwind CSS devDependencies...", flush=True)
        subprocess.run([npm, "install", "--no-audit", "--no-fund"], cwd=ui_root, check=True)
        has_tailwind = (ui_root / "node_modules/tailwindcss").is_dir()

    out_css = dist_dir / "styles/app.css"
    prebuilt_css = src_dir / "styles/app.css"
    if has_tailwind and npx:
        print("[ui] Compiling Tailwind CSS...", flush=True)
        subprocess.run(
            [npx, "tailwindcss", "-i", "src/input.css", "-o", "dist/styles/app.css", "--minify"],
            cwd=ui_root,
            check=True,
        )
    elif prebuilt_css.is_file():
        print("[ui] Using checked-in precompiled CSS fallback (ui/src/styles/app.css)", flush=True)
        shutil.copy2(prebuilt_css, out_css)
    else:
        raise InstallerBuildError(
            "Neither Tailwind CSS (`ui/node_modules/tailwindcss` + `npx`) nor fallback "
            f"`{prebuilt_css}` is available to build `ui/dist`."
        )

    for rel in ("index.html", "bridge.js", "i18n.js", "app.js"):
        shutil.copy2(src_dir / rel, dist_dir / rel)
    for asset in (src_dir / "assets").iterdir():
        if asset.is_file():
            shutil.copy2(asset, dist_dir / "assets" / asset.name)

    verify_offline_ui(dist_dir)
    print(f"[ui] Built offline UI into {dist_dir} (0 external URLs, 0 inline handlers).", flush=True)
    return dist_dir


def zip_directory(source_dir: Path, dest_zip: Path) -> None:
    write_zip_from_directory(source_dir, dest_zip, unix_permissions=False)


def resolve_wrsb_bin(wrsb_bin: Path | None, *, require_sandbox: bool = False) -> Path | None:
    if wrsb_bin is None:
        env_val = os.environ.get("WRSB_BIN", "").strip()
        if not env_val:
            if require_sandbox:
                raise InstallerBuildError(
                    "Sandbox program not found: pass --wrsb-bin <path to wrsb.exe> or set WRSB_BIN"
                )
            return None
        wrsb_bin = Path(env_val)
    resolved = wrsb_bin.resolve()
    if not resolved.is_file():
        raise InstallerBuildError(f"Sandbox binary not found: {resolved}")
    if resolved.name.lower() != "wrsb.exe":
        raise InstallerBuildError(f"The sandbox program must be named wrsb.exe: {resolved}")
    sums = resolved.parent / "SHA256SUMS"
    if sums.is_file():
        first_line = sums.read_text(encoding="utf-8", errors="replace").splitlines()[0:1]
        if first_line:
            expected = first_line[0].split()[0].lower()
            actual = sha256_file(resolved)
            if actual != expected:
                raise InstallerBuildError(f"SHA256 mismatch for the sandbox program: {resolved}")
    return resolved


def stage_payload(
    *,
    installer_root: Path,
    payload_dir: Path,
    version: str,
    profile: str,
    profile_dir: Path,
    desktop_zip: Path | None,
    core_bin: Path | None,
    tui_bin: Path | None,
    wrsb_bin: Path | None = None,
    require_sandbox: bool = False,
    include_sample_plugin: bool = False,
) -> dict:
    """Stage `core.zip`, profile plugins/components, and `payload-manifest.json`."""
    if not profile_dir.is_dir():
        raise InstallerBuildError(f"Profile directory not found: {profile_dir}")

    if payload_dir.exists():
        shutil.rmtree(payload_dir)
    (payload_dir / "components").mkdir(parents=True, exist_ok=True)
    (payload_dir / "plugins").mkdir(parents=True, exist_ok=True)

    profile_json = profile_dir / "installer-profile.json"
    if profile_json.is_file():
        shutil.copy2(profile_json, payload_dir / "installer-profile.json")

    profile_plugins = profile_dir / "plugins"
    if profile_plugins.is_dir():
        shutil.copytree(profile_plugins, payload_dir / "plugins", dirs_exist_ok=True)

    if include_sample_plugin:
        sample_src = installer_root / "examples/external-plugin"
        if sample_src.is_dir():
            shutil.copytree(sample_src, payload_dir / "plugins", dirs_exist_ok=True)

    icon_ico = installer_root / "crates/installer-app/icons/icon.ico"
    entries: list[dict[str, object]] = [
        stage_core_archive(
            core_zip=payload_dir / "core.zip",
            version=version,
            profile=profile,
            desktop_zip=desktop_zip,
            core_bin=core_bin,
            tui_bin=tui_bin,
            core_arcname="bin/codeagent.exe",
            tui_arcname="bin/tui/codeagent-tui.exe",
            extra_files=(("codeagent.ico", icon_ico),),
            unix_permissions=False,
            error_cls=InstallerBuildError,
        )
    ]

    resolved_wrsb = resolve_wrsb_bin(wrsb_bin, require_sandbox=require_sandbox)
    if resolved_wrsb is not None:
        with tempfile.TemporaryDirectory(prefix="codeagent-sandbox-stage-") as tmp:
            sandbox_stage = Path(tmp) / "comp_sandbox"
            sandbox_stage.mkdir(parents=True, exist_ok=True)
            shutil.copy2(resolved_wrsb, sandbox_stage / "wrsb.exe")
            for extra_name in ("LICENSE", "NOTICE"):
                extra_file = resolved_wrsb.parent / extra_name
                if extra_file.is_file():
                    shutil.copy2(extra_file, sandbox_stage / extra_name)
            sandbox_zip = payload_dir / "components/sandbox.zip"
            zip_directory(sandbox_stage, sandbox_zip)
            entries.append(
                {
                    "id": "sandbox",
                    "rel_path": "components/sandbox.zip",
                    "sha256": sha256_file(sandbox_zip),
                    "size_bytes": sandbox_zip.stat().st_size,
                    "unpacked_bytes": dir_size_bytes(sandbox_stage),
                }
            )

    entries.extend(
        stage_profile_components(
            payload_dir=payload_dir,
            profile_dir=profile_dir,
            profile=profile,
            version=version,
            unix_permissions=False,
            reserved_ids={
                "sandbox": (
                    "Component id 'sandbox' is reserved for the built-in sandbox; "
                    "remove it from {manifest}."
                )
            },
            error_cls=InstallerBuildError,
        )
    )

    manifest = {"version": version, "entries": entries}
    (payload_dir / "payload-manifest.json").write_text(
        json.dumps(manifest, indent=2) + "\n", encoding="utf-8"
    )
    print(f"[payload] Staged cleanly at {payload_dir} ({len(entries)} verified entries).", flush=True)
    return manifest


def compile_nsis(
    *,
    installer_root: Path,
    makensis: Path,
    version: str,
    output_exe: Path,
    installer_ui_exe: Path,
    payload_dir: Path,
    product_name: str = "CodeAgent",
    publisher: str = "CodeAgent",
) -> Path:
    """Compile `nsis/installer.nsi` using CLI defines so tracked files stay clean."""
    icon_ico = installer_root / "crates/installer-app/icons/icon.ico"
    nsi_script = installer_root / "nsis/installer.nsi"
    output_exe.parent.mkdir(parents=True, exist_ok=True)
    if output_exe.exists():
        output_exe.unlink()

    defines = {
        "PRODUCT_NAME": product_name,
        "PRODUCT_PUBLISHER": publisher,
        "PRODUCT_VERSION": version,
        "VI_VERSION": vi_product_version(version),
        "OUTPUT_EXE": normalize_nsis_host_path(output_exe),
        "ICON_PATH": normalize_nsis_host_path(icon_ico),
        "INSTALLER_UI_EXE": normalize_nsis_host_path(installer_ui_exe),
        "PAYLOAD_DIR": normalize_nsis_host_path(payload_dir),
        "PAYLOAD_GLOB": os.path.join(normalize_nsis_host_path(payload_dir), "*"),
    }
    cmd = [str(makensis)]
    for key, val in defines.items():
        cmd.append(f"-D{key}={val}")
    cmd.append(normalize_nsis_host_path(nsi_script))
    print(f"[nsis] {' '.join(cmd)}", flush=True)
    subprocess.run(cmd, cwd=installer_root, check=True)
    if not output_exe.is_file():
        raise InstallerBuildError(f"makensis succeeded but output missing: {output_exe}")
    return output_exe


def build_windows_installer(
    *,
    installer_root: Path = INSTALLER_ROOT,
    desktop_zip: Path | None = None,
    desktop_zip_dir: Path | None = None,
    core_bin: Path | None = None,
    tui_bin: Path | None = None,
    wrsb_bin: Path | None = None,
    require_sandbox: bool = False,
    version: str | None = None,
    profile: str = "external",
    profile_dir: Path | None = None,
    output_dir: Path | None = None,
    output_exe: Path | None = None,
    target: str = WINDOWS_TARGET,
    target_dir: Path | None = None,
    toolchain: str | None = None,
    locked: bool = True,
    offline: bool = False,
    allow_npm_install: bool = False,
    include_sample_plugin: bool = False,
    skip_cargo_build: bool = False,
    env: dict[str, str] | None = None,
) -> tuple[Path, str]:
    """Build `CodeAgent-Setup-<version>[-<profile>]-x64.exe` and return `(exe_path, sha256)`."""
    if desktop_zip is None and desktop_zip_dir is not None:
        desktop_zip = find_desktop_zip(desktop_zip_dir)

    if version is None and desktop_zip is not None:
        version = read_version_from_desktop_zip(desktop_zip)
    if not version:
        version = default_core_version(installer_root)

    resolved_profile_dir = profile_dir or (installer_root / "profiles" / profile)
    resolved_target_dir = target_dir or (installer_root / "target")
    host_is_windows = os.name == "nt"
    if toolchain is None and not host_is_windows:
        toolchain = "stable"

    # 1. Build offline frontend into ui/dist (required by tauri::generate_context!()).
    if not (skip_cargo_build and (installer_root / "ui/dist/index.html").is_file()):
        build_offline_ui(installer_root, allow_npm_install=allow_npm_install)

    # 2. Build or locate Rust installer binaries.
    cmd, run_env, rel_out = cargo_build_spec(
        host_is_windows=host_is_windows,
        target=target,
        toolchain=toolchain,
        locked=locked and (installer_root / "Cargo.lock").is_file(),
        offline=offline,
        env=env,
        target_dir=resolved_target_dir,
    )
    if not skip_cargo_build:
        print(f"[cargo] {' '.join(cmd)}", flush=True)
        subprocess.run(cmd, cwd=installer_root, env=run_env, check=True)

    bin_dir = resolved_target_dir.resolve() / rel_out
    installer_ui_exe = bin_dir / "codeagent-installer-ui.exe"
    if not installer_ui_exe.is_file():
        raise InstallerBuildError(f"Built installer UI binary missing: {installer_ui_exe}")

    # 3. Resolve output path.
    profile_tag = "" if profile == "external" else f"-{profile}"
    if output_exe is None:
        out_root = output_dir or (installer_root / "dist")
        output_exe = out_root / f"CodeAgent-Setup-{version}{profile_tag}-x64.exe"
    output_exe = output_exe.resolve()

    # 4. Stage payload in an isolated temp directory and compile NSIS SFX.
    makensis = find_makensis(installer_root)
    with tempfile.TemporaryDirectory(prefix="codeagent-installer-payload-") as tmp:
        payload_dir = Path(tmp) / "payload"
        stage_payload(
            installer_root=installer_root,
            payload_dir=payload_dir,
            version=version,
            profile=profile,
            profile_dir=resolved_profile_dir,
            desktop_zip=desktop_zip,
            core_bin=core_bin,
            tui_bin=tui_bin,
            wrsb_bin=wrsb_bin,
            require_sandbox=require_sandbox,
            include_sample_plugin=include_sample_plugin,
        )
        compile_nsis(
            installer_root=installer_root,
            makensis=makensis,
            version=version,
            output_exe=output_exe,
            installer_ui_exe=installer_ui_exe,
            payload_dir=payload_dir,
        )

    digest = sha256_file(output_exe)
    sha_file = output_exe.with_name(f"{output_exe.name}.sha256")
    atomic_write_text(sha_file, f"{digest}  {output_exe.name}\n", encoding="ascii")
    size_mb = output_exe.stat().st_size / (1024 * 1024)
    print(f"Packaged {output_exe.name} ({size_mb:.2f} MB) sha256={digest}", flush=True)
    return output_exe, digest


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--desktop-zip", type=Path, help="Path to codeagent-<ver>-windows-x64.zip")
    parser.add_argument(
        "--desktop-zip-dir",
        type=Path,
        help="Directory containing codeagent-*-windows-x64.zip (auto-selects latest)",
    )
    parser.add_argument("--core-bin", type=Path, help="Explicit path to codeagent.exe (if not using --desktop-zip)")
    parser.add_argument("--tui-bin", type=Path, help="Explicit path to codeagent-tui.exe (if not using --desktop-zip)")
    parser.add_argument("--wrsb-bin", type=Path, help="Optional path to WinRestrictedSandbox wrsb.exe")
    parser.add_argument("--require-sandbox", action="store_true", help="Fail if wrsb.exe is not provided")
    parser.add_argument("--version", help="Product version (defaults to desktop ZIP release.json or bootstrap Cargo.toml)")
    parser.add_argument("--profile", default="external", help="Installer profile under profiles/ (default: external)")
    parser.add_argument("--profile-dir", type=Path, help="Custom profile directory overriding --profile")
    parser.add_argument("--output-dir", type=Path, help="Directory for output EXE and .sha256")
    parser.add_argument("--output", type=Path, help="Exact output EXE file path")
    parser.add_argument("--target", default=WINDOWS_TARGET, help="Windows Rust target triple")
    parser.add_argument("--target-dir", type=Path, help="Cargo target directory for installer build cache")
    parser.add_argument("--toolchain", help="Rustup toolchain (defaults to 'stable' on Unix, host default on Windows)")
    parser.add_argument("--no-locked", action="store_true", help="Do not pass --locked to cargo")
    parser.add_argument("--offline", action="store_true", help="Pass --offline to cargo")
    parser.add_argument("--allow-npm-install", action="store_true", help="Run npm install if Tailwind is missing")
    parser.add_argument("--include-sample-plugin", action="store_true", help="Include sample external plugin")
    parser.add_argument("--skip-cargo-build", action="store_true", help="Reuse prebuilt installer UI binaries")
    parser.add_argument("--no-tui-bridge", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args(argv)

    try:
        build_windows_installer(
            desktop_zip=args.desktop_zip,
            desktop_zip_dir=args.desktop_zip_dir,
            core_bin=args.core_bin,
            tui_bin=args.tui_bin,
            wrsb_bin=args.wrsb_bin,
            require_sandbox=args.require_sandbox,
            version=args.version,
            profile=args.profile,
            profile_dir=args.profile_dir,
            output_dir=args.output_dir,
            output_exe=args.output,
            target=args.target,
            target_dir=args.target_dir,
            toolchain=args.toolchain,
            locked=not args.no_locked,
            offline=args.offline,
            allow_npm_install=args.allow_npm_install,
            include_sample_plugin=args.include_sample_plugin,
            skip_cargo_build=args.skip_cargo_build,
        )
    except (InstallerBuildError, OSError, subprocess.CalledProcessError, ValueError) as error:
        print(f"Windows installer packaging failed: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
