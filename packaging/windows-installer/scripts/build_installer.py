#!/usr/bin/env python3
"""Cross-platform Windows graphical installer builder (NSIS + Tauri v2).

Supports both:
- Linux CI cross-compilation (`cargo xwin build --target x86_64-pc-windows-msvc` + `llvm-rc` + Linux `makensis`)
- Native Windows builds (`cargo build` + `makensis.exe`)

Consumes an already-built `codeagent-<version>-windows-x64.zip` (avoiding duplicate Core/TUI
compilation in CI) or explicit `--core-bin` / `--tui-bin` paths, stages verified payload ZIPs
in an isolated temporary directory, and compiles `CodeAgent-Setup-<version>[-<profile>]-x64.exe`.
"""

from __future__ import annotations

import argparse
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
import zipfile

INSTALLER_ROOT = Path(__file__).resolve().parents[1]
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
    in_repo = installer_root.parents[1]
    if (in_repo / "apps/server/Cargo.toml").is_file():
        return in_repo
    sibling = installer_root.parent / "AgentCore"
    if (sibling / "apps/server/Cargo.toml").is_file():
        return sibling
    return None


def default_core_version(installer_root: Path = INSTALLER_ROOT) -> str:
    core_root = detect_core_root(installer_root)
    if core_root is not None:
        bootstrap_toml = core_root / "crates/core/bootstrap/Cargo.toml"
        if bootstrap_toml.is_file():
            data = tomllib.loads(bootstrap_toml.read_text(encoding="utf-8"))
            ver = data.get("package", {}).get("version")
            if isinstance(ver, str) and ver.strip():
                return ver.strip()
    ws_toml = installer_root / "Cargo.toml"
    data = tomllib.loads(ws_toml.read_text(encoding="utf-8"))
    return str(data["workspace"]["package"]["version"])


def find_desktop_zip(zip_dir: Path) -> Path:
    matches = sorted(zip_dir.glob("codeagent-*-windows-x64.zip"))
    if not matches:
        raise InstallerBuildError(f"No codeagent-*-windows-x64.zip found in {zip_dir}")
    if len(matches) > 1:
        # Pick the most recently modified archive if multiple exist in a reused directory.
        matches.sort(key=lambda p: p.stat().st_mtime, reverse=True)
    return matches[0]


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
    packages: tuple[str, ...] = ("codeagent-installer-app", "codeagent-tui-bridge"),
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


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        while chunk := fh.read(1024 * 1024):
            h.update(chunk)
    return h.hexdigest()


def dir_size_bytes(directory: Path) -> int:
    return sum(p.stat().st_size for p in directory.rglob("*") if p.is_file())


def zip_unpacked_bytes(zip_path: Path) -> int:
    with zipfile.ZipFile(zip_path, "r") as zf:
        return sum(info.file_size for info in zf.infolist())


def zip_directory(source_dir: Path, dest_zip: Path) -> None:
    dest_zip.parent.mkdir(parents=True, exist_ok=True)
    if dest_zip.exists():
        dest_zip.unlink()
    with zipfile.ZipFile(dest_zip, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=6) as zf:
        for file_path in sorted(source_dir.rglob("*")):
            if file_path.is_file():
                arcname = file_path.relative_to(source_dir).as_posix()
                zf.write(file_path, arcname)


def read_version_from_desktop_zip(desktop_zip: Path) -> str | None:
    with zipfile.ZipFile(desktop_zip, "r") as zf:
        if "release.json" in zf.namelist():
            meta = json.loads(zf.read("release.json").decode("utf-8"))
            ver = meta.get("version")
            if isinstance(ver, str) and ver.strip():
                return ver.strip()
    return None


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
    tui_bridge_bin: Path | None,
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

    with tempfile.TemporaryDirectory(prefix="codeagent-payload-stage-") as tmp:
        temp_stage = Path(tmp)
        core_stage = temp_stage / "core"
        (core_stage / "bin/tui").mkdir(parents=True, exist_ok=True)
        (core_stage / "config").mkdir(parents=True, exist_ok=True)

        if desktop_zip is not None:
            with zipfile.ZipFile(desktop_zip, "r") as zf:
                names = set(zf.namelist())
                if "bin/codeagent.exe" not in names or "bin/tui/codeagent-tui.exe" not in names:
                    raise InstallerBuildError(
                        f"Desktop ZIP {desktop_zip} must contain bin/codeagent.exe and bin/tui/codeagent-tui.exe"
                    )
                for member in sorted(names):
                    if member.endswith("/"):
                        continue
                    rel = Path(member)
                    if rel.is_absolute() or ".." in rel.parts:
                        raise InstallerBuildError(f"Unsafe entry in desktop ZIP: {member}")
                    if member == "bin/tui/codeagent-tui.exe" and tui_bridge_bin and tui_bridge_bin.is_file():
                        dest = core_stage / "bin/tui/codeagent-tui-bin.exe"
                    else:
                        dest = core_stage / rel
                    dest.parent.mkdir(parents=True, exist_ok=True)
                    with zf.open(member, "r") as src, dest.open("wb") as dst:
                        shutil.copyfileobj(src, dst)
            if tui_bridge_bin and tui_bridge_bin.is_file():
                shutil.copy2(tui_bridge_bin, core_stage / "bin/tui/codeagent-tui.exe")
        else:
            if not core_bin or not core_bin.is_file():
                raise InstallerBuildError(f"Core binary not found: {core_bin}")
            if not tui_bin or not tui_bin.is_file():
                raise InstallerBuildError(f"TUI binary not found: {tui_bin}")
            shutil.copy2(core_bin, core_stage / "bin/codeagent.exe")
            if tui_bridge_bin and tui_bridge_bin.is_file():
                shutil.copy2(tui_bridge_bin, core_stage / "bin/tui/codeagent-tui.exe")
                shutil.copy2(tui_bin, core_stage / "bin/tui/codeagent-tui-bin.exe")
            else:
                shutil.copy2(tui_bin, core_stage / "bin/tui/codeagent-tui.exe")

        default_yaml = core_stage / "config/default.yaml"
        if not default_yaml.is_file():
            default_yaml.write_text(
                f'mode: local\nversion: "{version}"\nprofile: "{profile}"\n',
                encoding="utf-8",
            )

        icon_ico = installer_root / "crates/installer-app/icons/icon.ico"
        if icon_ico.is_file():
            shutil.copy2(icon_ico, core_stage / "codeagent.ico")

        core_unpacked = dir_size_bytes(core_stage)
        core_zip = payload_dir / "core.zip"
        zip_directory(core_stage, core_zip)
        entries = [
            {
                "id": "core",
                "rel_path": "core.zip",
                "sha256": sha256_file(core_zip),
                "size_bytes": core_zip.stat().st_size,
                "unpacked_bytes": core_unpacked,
            }
        ]

        resolved_wrsb = resolve_wrsb_bin(wrsb_bin, require_sandbox=require_sandbox)
        if resolved_wrsb is not None:
            sandbox_stage = temp_stage / "comp_sandbox"
            sandbox_stage.mkdir(parents=True, exist_ok=True)
            shutil.copy2(resolved_wrsb, sandbox_stage / "wrsb.exe")
            for extra_name in ("LICENSE", "NOTICE"):
                extra_file = resolved_wrsb.parent / extra_name
                if extra_file.is_file():
                    shutil.copy2(extra_file, sandbox_stage / extra_name)
            sandbox_zip = payload_dir / "components/sandbox.zip"
            sandbox_zip.parent.mkdir(parents=True, exist_ok=True)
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

        seen_ids: set[str] = set()
        for mf in sorted((payload_dir / "plugins").glob("*.plugin.json")):
            parsed = json.loads(mf.read_text(encoding="utf-8-sig"))
            for comp in parsed.get("components") or []:
                comp_id = str(comp.get("id") or "").strip()
                if not comp_id or comp_id in seen_ids:
                    continue
                if comp_id == "sandbox":
                    raise InstallerBuildError(
                        f"Component id 'sandbox' is reserved for the built-in sandbox; remove it from {mf.name}."
                    )
                seen_ids.add(comp_id)
                rel_zip = str(comp.get("payload_zip") or f"components/{comp_id}.zip").replace("\\", "/")
                dest_zip = payload_dir / rel_zip
                dest_zip.parent.mkdir(parents=True, exist_ok=True)

                profile_zip = profile_dir / rel_zip
                profile_comp_dir = profile_dir / "components" / comp_id
                if profile_zip.is_file():
                    shutil.copy2(profile_zip, dest_zip)
                    unpacked = zip_unpacked_bytes(dest_zip)
                elif profile_comp_dir.is_dir():
                    unpacked = dir_size_bytes(profile_comp_dir)
                    zip_directory(profile_comp_dir, dest_zip)
                else:
                    comp_stage = temp_stage / f"comp_{comp_id}"
                    comp_stage.mkdir(parents=True, exist_ok=True)
                    meta = {
                        "component": comp_id,
                        "profile": profile,
                        "version": version,
                        "packaged_at": datetime.now(timezone.utc).isoformat(timespec="seconds").replace("+00:00", "Z"),
                    }
                    (comp_stage / "component-meta.json").write_text(
                        json.dumps(meta, indent=2) + "\n", encoding="utf-8"
                    )
                    unpacked = dir_size_bytes(comp_stage)
                    zip_directory(comp_stage, dest_zip)

                entries.append(
                    {
                        "id": comp_id,
                        "rel_path": rel_zip,
                        "sha256": sha256_file(dest_zip),
                        "size_bytes": dest_zip.stat().st_size,
                        "unpacked_bytes": unpacked,
                    }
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
    use_tui_bridge: bool = True,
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
    build_offline_ui(installer_root, allow_npm_install=allow_npm_install)

    # 2. Build or locate Rust installer binaries.
    cmd, run_env, rel_out = cargo_build_spec(
        host_is_windows=host_is_windows,
        target=target,
        toolchain=toolchain,
        locked=locked and (installer_root / "Cargo.lock").is_file(),
        offline=offline,
        target_dir=resolved_target_dir,
    )
    if not skip_cargo_build:
        print(f"[cargo] {' '.join(cmd)}", flush=True)
        subprocess.run(cmd, cwd=installer_root, env=run_env, check=True)

    bin_dir = resolved_target_dir.resolve() / rel_out
    installer_ui_exe = bin_dir / "codeagent-installer-ui.exe"
    tui_bridge_exe = bin_dir / "codeagent-tui-bridge.exe" if use_tui_bridge else None
    if not installer_ui_exe.is_file():
        raise InstallerBuildError(f"Built installer UI binary missing: {installer_ui_exe}")
    if tui_bridge_exe is not None and not tui_bridge_exe.is_file():
        raise InstallerBuildError(f"Built TUI bridge binary missing: {tui_bridge_exe}")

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
            tui_bridge_bin=tui_bridge_exe,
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
    sha_file.write_text(f"{digest}  {output_exe.name}\n", encoding="ascii")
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
    parser.add_argument("--no-tui-bridge", action="store_true", help="Package TUI directly without env bridge")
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
            use_tui_bridge=not args.no_tui_bridge,
        )
    except (InstallerBuildError, OSError, subprocess.CalledProcessError, ValueError) as error:
        print(f"Windows installer packaging failed: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
