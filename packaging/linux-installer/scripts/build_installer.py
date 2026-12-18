#!/usr/bin/env python3
"""Cross-platform Linux self-extracting `.run` & one-click `install.sh` builder.

Supports both:
- Linux cross-compilation via `cargo zigbuild --target <arch>-unknown-linux-gnu.2.28`
- Native Linux builds (`cargo build --release`) or pre-built `--cli-bin`

Consumes `codeagent-<version>-linux-{x64,arm64}.zip` (from `.ci/package_desktop.py`)
or explicit `--core-bin` / `--tui-bin`, shares regional profiles and external plugins
under `packaging/windows-installer/profiles/<profile>`, and outputs:
- `CodeAgent-Setup-<version>[-<profile>]-linux-{x64,arm64}.run`
- `CodeAgent-Setup-<version>[-<profile>]-linux-{x64,arm64}.run.sha256`
- `install[-<profile>].sh`
"""

from __future__ import annotations

import argparse
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import platform as py_platform
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import zipfile

LINUX_INSTALLER_ROOT = Path(__file__).resolve().parents[1]
WINDOWS_INSTALLER_ROOT = LINUX_INSTALLER_ROOT.parent / "windows-installer"

PLATFORM_TARGETS = {
    "linux-x64": ("x86_64-unknown-linux-gnu", "x64"),
    "linux-arm64": ("aarch64-unknown-linux-gnu", "arm64"),
}


class LinuxInstallerBuildError(RuntimeError):
    """Raised when building or packaging the Linux installer fails."""


def detect_core_root(linux_installer_root: Path = LINUX_INSTALLER_ROOT) -> Path | None:
    candidate = linux_installer_root.parents[1]
    if (candidate / "apps/server/Cargo.toml").is_file():
        return candidate
    return None


def default_core_version(
    linux_installer_root: Path = LINUX_INSTALLER_ROOT,
    windows_installer_root: Path = WINDOWS_INSTALLER_ROOT,
) -> str:
    core_root = detect_core_root(linux_installer_root)
    if core_root is not None:
        bootstrap_toml = core_root / "crates/core/bootstrap/Cargo.toml"
        if bootstrap_toml.is_file():
            data = tomllib.loads(bootstrap_toml.read_text(encoding="utf-8"))
            ver = data.get("package", {}).get("version")
            if isinstance(ver, str) and ver.strip():
                return ver.strip()
    ws_toml = windows_installer_root / "Cargo.toml"
    data = tomllib.loads(ws_toml.read_text(encoding="utf-8"))
    return str(data["workspace"]["package"]["version"])


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def dir_size_bytes(path: Path) -> int:
    return sum(p.stat().st_size for p in path.rglob("*") if p.is_file())


def zip_unpacked_bytes(zip_path: Path) -> int:
    with zipfile.ZipFile(zip_path, "r") as zf:
        return sum(info.file_size for info in zf.infolist() if not info.is_dir())


def _is_unix_executable_rel(rel_posix: str) -> bool:
    if rel_posix.startswith("bin/"):
        return True
    return rel_posix.endswith((".sh", ".run")) or rel_posix == "uninstall"


def zip_directory_unix(source_dir: Path, out_zip: Path) -> None:
    """Create a ZIP preserving Unix 0755 permissions on executables cleanly on any host OS."""
    out_zip.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(out_zip, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=6) as zf:
        for file_path in sorted(source_dir.rglob("*")):
            if not file_path.is_file():
                continue
            rel = file_path.relative_to(source_dir).as_posix()
            info = zipfile.ZipInfo(rel, date_time=(2026, 1, 1, 0, 0, 0))
            info.create_system = 3  # UNIX so permission bits stay intact across extraction hosts
            mode = 0o755 if _is_unix_executable_rel(rel) else 0o644
            info.external_attr = (0o100000 | mode) << 16
            info.compress_type = zipfile.ZIP_DEFLATED
            zf.writestr(info, file_path.read_bytes())


def find_desktop_zip(zip_dir: Path, target_platform: str) -> Path:
    matches = sorted(zip_dir.glob(f"codeagent-*-{target_platform}.zip"))
    if not matches:
        raise LinuxInstallerBuildError(
            f"No codeagent-*-{target_platform}.zip found in {zip_dir}"
        )
    if len(matches) > 1:
        matches.sort(key=lambda p: p.stat().st_mtime, reverse=True)
    return matches[0]


def normalize_host_arch(machine: str) -> str:
    m = machine.strip().lower()
    if m in ("x86_64", "amd64", "x64"):
        return "linux-x64"
    if m in ("aarch64", "arm64"):
        return "linux-arm64"
    return ""


def cargo_build_spec(
    *,
    target_platform: str,
    host_system: str,
    host_machine: str,
    toolchain: str | None = "stable",
    locked: bool = True,
    offline: bool = False,
    use_zigbuild: bool | None = None,
) -> tuple[list[str], str, str]:
    """Return `(cargo_cmd, rust_target, binary_rel_path)` for compiling `codeagent-installer-cli`."""
    if target_platform not in PLATFORM_TARGETS:
        raise LinuxInstallerBuildError(f"Unsupported Linux installer platform: {target_platform}")

    rust_target, _ = PLATFORM_TARGETS[target_platform]
    host_is_linux = host_system.strip().lower() == "linux"
    native_arch_matches = host_is_linux and normalize_host_arch(host_machine) == target_platform

    if use_zigbuild is None:
        use_zigbuild = not native_arch_matches

    cmd: list[str] = ["cargo"]
    if toolchain and toolchain.strip():
        cmd.append(f"+{toolchain.strip()}")

    if use_zigbuild:
        cmd.extend(["zigbuild", "--target", f"{rust_target}.2.28"])
    else:
        cmd.extend(["build", "--target", rust_target])

    cmd.extend(["--release", "-p", "codeagent-installer-cli", "--bin", "codeagent-installer-cli"])
    if locked:
        cmd.append("--locked")
    if offline:
        cmd.append("--offline")

    return cmd, rust_target, f"{rust_target}/release/codeagent-installer-cli"


def _manifest_matches_linux(parsed: dict) -> bool:
    platforms = parsed.get("platforms") or []
    if not platforms:
        return True
    normalized = {str(p).strip().lower() for p in platforms if str(p).strip()}
    return bool(normalized & {"linux", "unix"})


def stage_linux_payload(
    *,
    installer_root: Path = WINDOWS_INSTALLER_ROOT,
    profile: str,
    version: str,
    desktop_zip: Path | None,
    core_bin: Path | None,
    tui_bin: Path | None,
    payload_dir: Path,
) -> dict:
    """Stage `core.zip`, profile plugins/components, and `payload-manifest.json`."""
    profile_dir = installer_root / "profiles" / profile
    if not profile_dir.is_dir():
        raise LinuxInstallerBuildError(f"Profile directory not found: {profile_dir}")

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

    with tempfile.TemporaryDirectory(prefix="codeagent-linux-stage-") as tmp:
        temp_stage = Path(tmp)
        core_stage = temp_stage / "core"
        (core_stage / "bin/tui").mkdir(parents=True, exist_ok=True)
        (core_stage / "config").mkdir(parents=True, exist_ok=True)

        if desktop_zip is not None:
            with zipfile.ZipFile(desktop_zip, "r") as zf:
                names = set(zf.namelist())
                if "bin/codeagent" not in names or "bin/tui/codeagent-tui" not in names:
                    raise LinuxInstallerBuildError(
                        f"Desktop ZIP {desktop_zip} must contain bin/codeagent and bin/tui/codeagent-tui"
                    )
                for member in sorted(names):
                    if member.endswith("/"):
                        continue
                    rel = Path(member)
                    if rel.is_absolute() or ".." in rel.parts:
                        raise LinuxInstallerBuildError(f"Unsafe entry in desktop ZIP: {member}")
                    dest = core_stage / rel
                    dest.parent.mkdir(parents=True, exist_ok=True)
                    with zf.open(member, "r") as src, dest.open("wb") as dst:
                        shutil.copyfileobj(src, dst)
        else:
            if not core_bin or not core_bin.is_file():
                raise LinuxInstallerBuildError(f"Core binary not found: {core_bin}")
            if not tui_bin or not tui_bin.is_file():
                raise LinuxInstallerBuildError(f"TUI binary not found: {tui_bin}")
            shutil.copy2(core_bin, core_stage / "bin/codeagent")
            shutil.copy2(tui_bin, core_stage / "bin/tui/codeagent-tui")

        default_yaml = core_stage / "config/default.yaml"
        if not default_yaml.is_file():
            default_yaml.write_text(
                f'mode: local\nversion: "{version}"\nprofile: "{profile}"\n',
                encoding="utf-8",
            )

        core_unpacked = dir_size_bytes(core_stage)
        core_zip = payload_dir / "core.zip"
        zip_directory_unix(core_stage, core_zip)
        entries = [
            {
                "id": "core",
                "rel_path": "core.zip",
                "sha256": sha256_file(core_zip),
                "size_bytes": core_zip.stat().st_size,
                "unpacked_bytes": core_unpacked,
            }
        ]

        seen_ids: set[str] = set()
        for mf in sorted((payload_dir / "plugins").glob("*.plugin.json")):
            parsed = json.loads(mf.read_text(encoding="utf-8-sig"))
            if not _manifest_matches_linux(parsed):
                continue
            for comp in parsed.get("components") or []:
                if not _manifest_matches_linux(comp):
                    continue
                comp_id = str(comp.get("id") or "").strip()
                if not comp_id or comp_id in seen_ids:
                    continue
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
                    zip_directory_unix(profile_comp_dir, dest_zip)
                else:
                    comp_stage = temp_stage / f"comp_{comp_id}"
                    comp_stage.mkdir(parents=True, exist_ok=True)
                    meta = {
                        "component": comp_id,
                        "profile": profile,
                        "platform": "linux",
                        "version": version,
                        "packaged_at": datetime.now(timezone.utc)
                        .isoformat(timespec="seconds")
                        .replace("+00:00", "Z"),
                    }
                    (comp_stage / "component-meta.json").write_text(
                        json.dumps(meta, indent=2) + "\n", encoding="utf-8"
                    )
                    unpacked = dir_size_bytes(comp_stage)
                    zip_directory_unix(comp_stage, dest_zip)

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
    return manifest


def _render_run_header(version: str, profile: str, target_platform: str) -> str:
    return f"""#!/bin/sh
# CodeAgent self-extracting Linux installer ({version}, {profile}, {target_platform})
set -eu

SELF_PATH="$0"
case "$SELF_PATH" in
  */*) ;;
  *) SELF_PATH="$(command -v "$SELF_PATH" 2>/dev/null || printf '%s' "$0")" ;;
esac

TMP_ROOT="${{TMPDIR:-/tmp}}"
mkdir -p "$TMP_ROOT" 2>/dev/null || TMP_ROOT="/tmp"
WORKDIR="$(mktemp -d "$TMP_ROOT/codeagent-setup.XXXXXX")"

cleanup() {{
  rm -rf "$WORKDIR"
}}
trap cleanup EXIT HUP INT TERM

ARCHIVE_LINE="$(awk '/^__ARCHIVE_BELOW__$/ {{ print NR + 1; exit 0; }}' "$SELF_PATH")"
if [ -z "$ARCHIVE_LINE" ]; then
  echo "[ERROR] Corrupted CodeAgent installer bundle: missing archive marker." >&2
  exit 1
fi

tail -n +"$ARCHIVE_LINE" "$SELF_PATH" | tar -xzf - -C "$WORKDIR"
chmod +x "$WORKDIR/codeagent-installer-cli"

rc=0
"$WORKDIR/codeagent-installer-cli" --payload-dir "$WORKDIR/payload" "$@" || rc=$?
exit "$rc"
__ARCHIVE_BELOW__
""".replace("\r\n", "\n")


def _tar_add_tree(tar: tarfile.TarFile, root: Path, arc_prefix: str) -> None:
    for item in sorted(root.rglob("*")):
        rel = item.relative_to(root).as_posix()
        arcname = f"{arc_prefix}/{rel}" if arc_prefix else rel
        info = tarfile.TarInfo(name=arcname)
        info.mtime = 1767225600
        info.uid = 0
        info.gid = 0
        info.uname = "root"
        info.gname = "root"
        if item.is_dir():
            info.type = tarfile.DIRTYPE
            info.mode = 0o755
            tar.addfile(info)
        elif item.is_file():
            info.size = item.stat().st_size
            info.mode = 0o755 if _is_unix_executable_rel(rel) or rel == "codeagent-installer-cli" else 0o644
            with item.open("rb") as fh:
                tar.addfile(info, fh)


def build_self_extracting_run(
    *,
    cli_bin: Path,
    payload_dir: Path,
    output_run: Path,
    version: str,
    profile: str,
    target_platform: str,
) -> Path:
    """Bundle `codeagent-installer-cli` + `payload/` into a single-file POSIX `.run`."""
    if not cli_bin.is_file():
        raise LinuxInstallerBuildError(f"Installer CLI binary not found: {cli_bin}")
    if not (payload_dir / "payload-manifest.json").is_file():
        raise LinuxInstallerBuildError(f"Payload manifest missing in {payload_dir}")

    output_run.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="codeagent-run-tar-") as tmp:
        tar_path = Path(tmp) / "bundle.tar.gz"
        with tarfile.open(tar_path, "w:gz") as tar:
            cli_info = tarfile.TarInfo(name="codeagent-installer-cli")
            cli_info.size = cli_bin.stat().st_size
            cli_info.mode = 0o755
            cli_info.mtime = 1767225600
            cli_info.uid = 0
            cli_info.gid = 0
            cli_info.uname = "root"
            cli_info.gname = "root"
            with cli_bin.open("rb") as fh:
                tar.addfile(cli_info, fh)
            _tar_add_tree(tar, payload_dir, "payload")

        header_bytes = _render_run_header(version, profile, target_platform).encode("utf-8")
        with output_run.open("wb") as out:
            out.write(header_bytes)
            with tar_path.open("rb") as tf:
                shutil.copyfileobj(tf, out)

    try:
        output_run.chmod(0o755)
    except OSError:
        pass
    return output_run


def installer_run_filename(version: str, profile: str, target_platform: str) -> str:
    _, arch_tag = PLATFORM_TARGETS[target_platform]
    if profile == "external":
        return f"CodeAgent-Setup-{version}-linux-{arch_tag}.run"
    return f"CodeAgent-Setup-{version}-{profile}-linux-{arch_tag}.run"


def install_script_filename(profile: str) -> str:
    return "install.sh" if profile == "external" else f"install-{profile}.sh"


def render_one_click_install_script(
    *,
    version: str,
    profile: str,
    default_base_url: str = "",
) -> str:
    """Generate a POSIX shell bootstrapper supporting both one-line download+install and sourced shell activation."""
    profile_suffix = "" if profile == "external" else f"-{profile}"
    return f"""#!/bin/sh
# One-click CodeAgent Linux installer & immediate shell environment activator.
# Usage:
#   # Install + activate in current terminal immediately (bash/zsh):
#   source <(curl -fsSL "<URL>/{install_script_filename(profile)}")
#   # Standard one-line install (updates RC files for future terminals):
#   curl -fsSL "<URL>/{install_script_filename(profile)}" | sh
#   # Silent custom prefix:
#   sh {install_script_filename(profile)} --silent --install-dir "$HOME/.local/share/CodeAgentCLI"

_ca_is_sourced=0
if [ -n "${{BASH_VERSION:-}}${{ZSH_VERSION:-}}" ]; then
  if (return 0 2>/dev/null); then
    _ca_is_sourced=1
  fi
else
  # dash/ash return 0 for (return 0) even outside functions and swallow top-level `return rc`.
  case "$0" in
    *install*.sh) _ca_is_sourced=0 ;;
    *)
      if (return 0 2>/dev/null); then
        _ca_is_sourced=1
      fi
      ;;
  esac
fi

_codeagent_bootstrap_main() {{
  _ca_version="${{CODEAGENT_VERSION:-{version}}}"
  _ca_profile_suffix="{profile_suffix}"
  _ca_base_url="${{CODEAGENT_BASE_URL:-{default_base_url}}}"
  _ca_skip_checksum=0
  _ca_local_run=""
  _ca_lang="zh"
  case "${{CODEAGENT_LANG:-}}" in
    en*|EN*) _ca_lang="en" ;;
  esac

  # Parse bootstrap-only flags and forward remaining arguments to the .run installer
  _ca_fwd_args_dir="$(mktemp -d "${{TMPDIR:-/tmp}}/codeagent-bootstrap.XXXXXX")" || return 1
  _ca_env_marker="$_ca_fwd_args_dir/env_path.txt"
  _ca_dl_run=""

  _ca_cleanup_bootstrap() {{
    rm -rf "$_ca_fwd_args_dir" 2>/dev/null || true
  }}

  set -- "$@"
  _ca_arg_count=0
  _ca_has_silent=0
  _ca_args_file="$_ca_fwd_args_dir/args.sh"
  : > "$_ca_args_file"

  while [ "$#" -gt 0 ]; do
    case "$1" in
      --base-url)
        shift
        [ "$#" -gt 0 ] || {{ echo "[ERROR] --base-url requires a value" >&2; _ca_cleanup_bootstrap; return 1; }}
        _ca_base_url="$1"
        ;;
      --version)
        shift
        [ "$#" -gt 0 ] || {{ echo "[ERROR] --version requires a value" >&2; _ca_cleanup_bootstrap; return 1; }}
        _ca_version="$1"
        ;;
      --run-file)
        shift
        [ "$#" -gt 0 ] || {{ echo "[ERROR] --run-file requires a path" >&2; _ca_cleanup_bootstrap; return 1; }}
        _ca_local_run="$1"
        ;;
      --skip-checksum)
        _ca_skip_checksum=1
        ;;
      -y|--silent)
        _ca_has_silent=1
        _ca_escaped="$(printf '%s' "$1" | sed "s/'/'\\\\''/g")"
        printf " '%s'" "$_ca_escaped" >> "$_ca_args_file"
        _ca_arg_count=$((_ca_arg_count + 1))
        ;;
      --lang)
        shift
        [ "$#" -gt 0 ] || {{ echo "[ERROR] --lang requires a value" >&2; _ca_cleanup_bootstrap; return 1; }}
        case "$1" in
          en|EN) _ca_lang="en" ;;
          zh|ZH) _ca_lang="zh" ;;
        esac
        _ca_escaped="$(printf '%s' "$1" | sed "s/'/'\\\\''/g")"
        printf " --lang '%s'" "$_ca_escaped" >> "$_ca_args_file"
        _ca_arg_count=$((_ca_arg_count + 2))
        ;;
      --lang=*)
        case "${{1#--lang=}}" in
          en|EN) _ca_lang="en" ;;
          zh|ZH) _ca_lang="zh" ;;
        esac
        _ca_escaped="$(printf '%s' "$1" | sed "s/'/'\\\\''/g")"
        printf " '%s'" "$_ca_escaped" >> "$_ca_args_file"
        _ca_arg_count=$((_ca_arg_count + 1))
        ;;
      *)
        _ca_escaped="$(printf '%s' "$1" | sed "s/'/'\\\\''/g")"
        printf " '%s'" "$_ca_escaped" >> "$_ca_args_file"
        _ca_arg_count=$((_ca_arg_count + 1))
        ;;
    esac
    shift
  done

  _ca_uname_s="$(uname -s 2>/dev/null || printf unknown)"
  case "$_ca_uname_s" in
    Linux|linux) ;;
    *)
      echo "[ERROR] Unsupported OS: $_ca_uname_s (expected Linux)" >&2
      _ca_cleanup_bootstrap
      return 1
      ;;
  esac

  _ca_uname_m="$(uname -m 2>/dev/null || printf unknown)"
  case "$_ca_uname_m" in
    x86_64|amd64) _ca_arch="x64" ;;
    aarch64|arm64) _ca_arch="arm64" ;;
    *)
      echo "[ERROR] Unsupported CPU architecture: $_ca_uname_m (supported: x86_64, aarch64)" >&2
      _ca_cleanup_bootstrap
      return 1
      ;;
  esac

  _ca_run_name="CodeAgent-Setup-${{_ca_version}}${{_ca_profile_suffix}}-linux-${{_ca_arch}}.run"

  if [ -z "$_ca_local_run" ]; then
    _ca_script_dir="."
    case "$0" in
      */*) _ca_script_dir="$(cd "$(dirname "$0")" 2>/dev/null && pwd || printf '.')" ;;
    esac
    if [ -f "$_ca_script_dir/$_ca_run_name" ]; then
      _ca_local_run="$_ca_script_dir/$_ca_run_name"
    elif [ -f "./$_ca_run_name" ]; then
      _ca_local_run="./$_ca_run_name"
    fi
  fi

  if [ -z "$_ca_local_run" ]; then
    if [ -z "$_ca_base_url" ]; then
      echo "[ERROR] Local $_ca_run_name not found and CODEAGENT_BASE_URL / --base-url is unset." >&2
      echo "        Provide --base-url https://your-mirror/releases/v$_ca_version or --run-file <path>" >&2
      _ca_cleanup_bootstrap
      return 1
    fi
    _ca_trimmed_url="$(printf '%s' "$_ca_base_url" | sed 's:/*$::')"
    _ca_run_url="$_ca_trimmed_url/$_ca_run_name"
    _ca_sha_url="$_ca_run_url.sha256"
    _ca_dl_run="$_ca_fwd_args_dir/$_ca_run_name"
    _ca_dl_sha="$_ca_fwd_args_dir/$_ca_run_name.sha256"

    if [ "$_ca_lang" = "en" ]; then
      echo "[CodeAgent] Downloading $_ca_run_url ..."
    else
      echo "[CodeAgent] 正在下载安装包: $_ca_run_url ..."
    fi
    if command -v curl >/dev/null 2>&1; then
      curl -fsSL "$_ca_run_url" -o "$_ca_dl_run" || {{
        echo "[ERROR] Failed to download $_ca_run_url" >&2
        _ca_cleanup_bootstrap
        return 1
      }}
      if [ "$_ca_skip_checksum" -eq 0 ]; then
        curl -fsSL "$_ca_sha_url" -o "$_ca_dl_sha" 2>/dev/null || true
      fi
    elif command -v wget >/dev/null 2>&1; then
      wget -qO "$_ca_dl_run" "$_ca_run_url" || {{
        echo "[ERROR] Failed to download $_ca_run_url" >&2
        _ca_cleanup_bootstrap
        return 1
      }}
      if [ "$_ca_skip_checksum" -eq 0 ]; then
        wget -qO "$_ca_dl_sha" "$_ca_sha_url" 2>/dev/null || true
      fi
    else
      echo "[ERROR] Neither curl nor wget is installed." >&2
      _ca_cleanup_bootstrap
      return 1
    fi

    if [ "$_ca_skip_checksum" -eq 0 ] && [ -s "$_ca_dl_sha" ]; then
      _ca_expected_sha="$(awk 'NF>=1 {{print $1; exit}}' "$_ca_dl_sha")"
      _ca_actual_sha=""
      if command -v sha256sum >/dev/null 2>&1; then
        _ca_actual_sha="$(sha256sum "$_ca_dl_run" | awk '{{print $1}}')"
      elif command -v shasum >/dev/null 2>&1; then
        _ca_actual_sha="$(shasum -a 256 "$_ca_dl_run" | awk '{{print $1}}')"
      fi
      if [ -n "$_ca_actual_sha" ] && [ "$_ca_actual_sha" != "$_ca_expected_sha" ]; then
        echo "[ERROR] SHA-256 mismatch for $_ca_run_name (expected $_ca_expected_sha, got $_ca_actual_sha)" >&2
        _ca_cleanup_bootstrap
        return 1
      fi
      if [ "$_ca_lang" = "en" ]; then
        echo "[CodeAgent] SHA-256 verified."
      else
        echo "[CodeAgent] 安装包完整性校验通过 (SHA-256)。"
      fi
    fi
    _ca_local_run="$_ca_dl_run"
  fi

  chmod +x "$_ca_local_run" 2>/dev/null || true

  # In piped execution (non-TTY stdin), default to --silent unless user supplied -y/--silent
  _ca_auto_silent=""
  if [ ! -t 0 ] && [ "$_ca_has_silent" -eq 0 ]; then
    _ca_auto_silent=" --silent"
  fi

  _ca_extra_args="$(cat "$_ca_args_file")"
  _ca_rc=0
  CODEAGENT_BOOTSTRAP_SOURCED="$_ca_is_sourced" eval "sh \"$_ca_local_run\" --write-env-path-to \"$_ca_env_marker\"$_ca_auto_silent$_ca_extra_args" || _ca_rc=$?

  if [ "$_ca_rc" -eq 0 ] && [ -s "$_ca_env_marker" ]; then
    if [ -s "$_ca_env_marker.lang" ]; then
      _ca_lang="$(cat "$_ca_env_marker.lang" | tr -d '\\r\\n')"
    fi
    _ca_env_sh="$(cat "$_ca_env_marker" | tr -d '\\r\\n')"
    if [ "$_ca_is_sourced" -eq 1 ] && [ -f "$_ca_env_sh" ]; then
      # Activate PATH and CLI_INSTALL_DIR directly in the caller's shell
      . "$_ca_env_sh"
      if [ "$_ca_lang" = "en" ]; then
        echo "[CodeAgent] Activated environment variables in current shell (CLI_INSTALL_DIR=${{CLI_INSTALL_DIR:-}})."
      else
        echo "[CodeAgent] 已在当前终端自动激活环境变量（CLI_INSTALL_DIR=${{CLI_INSTALL_DIR:-}}），直接输入 codeagent 即可使用！"
      fi
    fi
  fi

  _ca_cleanup_bootstrap
  return "$_ca_rc"
}}

_codeagent_bootstrap_main "$@"
_ca_final_rc=$?
unset -f _codeagent_bootstrap_main 2>/dev/null || true
if [ "$_ca_is_sourced" -eq 1 ]; then
  unset _ca_is_sourced
  return "$_ca_final_rc"
else
  unset _ca_is_sourced
  exit "$_ca_final_rc"
fi
""".replace("\r\n", "\n")


def build_linux_installer(
    *,
    target_platform: str = "linux-x64",
    desktop_zip: Path | None = None,
    desktop_zip_dir: Path | None = None,
    core_bin: Path | None = None,
    tui_bin: Path | None = None,
    cli_bin: Path | None = None,
    skip_cargo_build: bool = False,
    version: str | None = None,
    profile: str = "external",
    output_dir: Path | None = None,
    target_dir: Path | None = None,
    toolchain: str | None = "stable",
    locked: bool = True,
    offline: bool = False,
    use_zigbuild: bool | None = None,
    default_base_url: str = "",
    installer_root: Path | None = None,
) -> tuple[Path, str, Path]:
    """Build single-file `.run`, `.run.sha256`, and `install[-<profile>].sh`.

    Returns `(run_path, run_sha256_hex, install_sh_path)`.
    """
    resolved_version = version or default_core_version()
    resolved_installer_root = (installer_root or WINDOWS_INSTALLER_ROOT).resolve()
    out_dir = (output_dir or (LINUX_INSTALLER_ROOT / "dist")).resolve()
    cargo_target_dir = (target_dir or (WINDOWS_INSTALLER_ROOT / "target")).resolve()

    if desktop_zip is None and desktop_zip_dir is not None and (core_bin is None or tui_bin is None):
        desktop_zip = find_desktop_zip(desktop_zip_dir, target_platform)

    if cli_bin is None:
        cmd, _rust_target, bin_rel = cargo_build_spec(
            target_platform=target_platform,
            host_system=py_platform.system(),
            host_machine=py_platform.machine(),
            toolchain=toolchain,
            locked=locked,
            offline=offline,
            use_zigbuild=use_zigbuild,
        )
        cli_bin = cargo_target_dir / bin_rel
        if not skip_cargo_build:
            env = {**os.environ, "CARGO_TARGET_DIR": str(cargo_target_dir)}
            print(f"[cargo] {' '.join(cmd)}", flush=True)
            subprocess.run(cmd, cwd=WINDOWS_INSTALLER_ROOT, env=env, check=True)

    run_name = installer_run_filename(resolved_version, profile, target_platform)
    output_run = out_dir / run_name
    sha_path = out_dir / f"{run_name}.sha256"
    install_sh_path = out_dir / install_script_filename(profile)

    with tempfile.TemporaryDirectory(prefix="codeagent-linux-payload-") as tmp:
        payload_dir = Path(tmp) / "payload"
        stage_linux_payload(
            installer_root=resolved_installer_root,
            profile=profile,
            version=resolved_version,
            desktop_zip=desktop_zip,
            core_bin=core_bin,
            tui_bin=tui_bin,
            payload_dir=payload_dir,
        )
        build_self_extracting_run(
            cli_bin=cli_bin,
            payload_dir=payload_dir,
            output_run=output_run,
            version=resolved_version,
            profile=profile,
            target_platform=target_platform,
        )

    digest = sha256_file(output_run)
    sha_path.write_text(f"{digest}  {output_run.name}\n", encoding="ascii")

    install_sh_content = render_one_click_install_script(
        version=resolved_version,
        profile=profile,
        default_base_url=default_base_url,
    )
    install_sh_path.write_bytes(install_sh_content.encode("utf-8"))
    try:
        install_sh_path.chmod(0o755)
    except OSError:
        pass

    print(
        f"[installer] Built {output_run} ({output_run.stat().st_size} bytes) sha256={digest}",
        flush=True,
    )
    print(f"[installer] Generated {install_sh_path}", flush=True)
    return output_run, digest, install_sh_path


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--platform",
        choices=sorted(PLATFORM_TARGETS),
        default="linux-x64",
        help="Target Linux architecture",
    )
    parser.add_argument("--desktop-zip", type=Path, help="Path to codeagent-<ver>-linux-{x64,arm64}.zip")
    parser.add_argument("--desktop-zip-dir", type=Path, help="Directory containing desktop ZIPs")
    parser.add_argument("--core-bin", type=Path, help="Explicit path to Linux codeagent binary")
    parser.add_argument("--tui-bin", type=Path, help="Explicit path to Linux codeagent-tui binary")
    parser.add_argument("--cli-bin", type=Path, help="Pre-built codeagent-installer-cli binary")
    parser.add_argument("--skip-cargo-build", action="store_true", help="Reuse existing --cli-bin / target binary")
    parser.add_argument("--version", help="Override product version")
    parser.add_argument(
        "--profile",
        default=os.environ.get("CODEAGENT_INSTALLER_PROFILE", "external"),
        help="Profile directory under packaging/windows-installer/profiles/",
    )
    parser.add_argument("--output-dir", type=Path, default=LINUX_INSTALLER_ROOT / "dist")
    parser.add_argument("--target-dir", type=Path, default=WINDOWS_INSTALLER_ROOT / "target")
    parser.add_argument("--toolchain", default="stable", help="Rustup toolchain (empty to use default)")
    parser.add_argument("--no-locked", action="store_true")
    parser.add_argument("--offline", action="store_true")
    parser.add_argument("--default-base-url", default=os.environ.get("CODEAGENT_BASE_URL", ""))
    return parser.parse_args(argv)


def main() -> None:
    args = parse_args()
    try:
        build_linux_installer(
            target_platform=args.platform,
            desktop_zip=args.desktop_zip,
            desktop_zip_dir=args.desktop_zip_dir,
            core_bin=args.core_bin,
            tui_bin=args.tui_bin,
            cli_bin=args.cli_bin,
            skip_cargo_build=args.skip_cargo_build,
            version=args.version,
            profile=args.profile,
            output_dir=args.output_dir,
            target_dir=args.target_dir,
            toolchain=args.toolchain or None,
            locked=not args.no_locked,
            offline=args.offline,
            default_base_url=args.default_base_url,
        )
    except (LinuxInstallerBuildError, subprocess.CalledProcessError, OSError, ValueError) as exc:
        sys.exit(f"[ERROR] {exc}")


if __name__ == "__main__":
    main()
