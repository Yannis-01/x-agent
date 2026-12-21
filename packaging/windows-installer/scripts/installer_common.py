#!/usr/bin/env python3
"""Shared cross-platform installer payload & streaming archive helpers.

Used by both:
- `packaging/windows-installer/scripts/build_installer.py`
- `packaging/linux-installer/scripts/build_installer.py`
"""

from __future__ import annotations

from collections.abc import Callable, Sequence
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import shutil
import tempfile
import tomllib
from typing import BinaryIO
import zipfile

FAST_ZIP_COMPRESSLEVEL = 4
STREAM_CHUNK_BYTES = 1024 * 1024
FIXED_ZIP_DATETIME = (2026, 1, 1, 0, 0, 0)


class HashingWriter:
    """Non-seekable sequential writer computing SHA-256 and byte length in flight."""

    def __init__(self, fileobj: BinaryIO) -> None:
        self._fh = fileobj
        self._hasher = hashlib.sha256()
        self.bytes_written = 0

    def write(self, data: bytes | bytearray | memoryview) -> int:
        written = self._fh.write(data)
        if written is None:
            written = len(data)
        if written == len(data):
            self._hasher.update(data)
        else:
            self._hasher.update(memoryview(data)[:written])
        self.bytes_written += written
        return written

    def flush(self) -> None:
        self._fh.flush()

    def tell(self) -> int:
        return self.bytes_written

    def seekable(self) -> bool:
        return False

    def hexdigest(self) -> str:
        return self._hasher.hexdigest()


def sha256_file(path: Path) -> str:
    with path.open("rb") as fh:
        return hashlib.file_digest(fh, "sha256").hexdigest()


def atomic_write_bytes(path: Path, data: bytes, *, mode: int | None = None) -> Path:
    """Atomically write `data` to `path` via a sibling temporary file and `os.replace`."""
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(prefix=f".{path.name}.", suffix=".tmp", dir=path.parent)
    tmp_path = Path(tmp_name)
    try:
        with os.fdopen(fd, "wb") as fh:
            fh.write(data)
        if mode is not None:
            try:
                tmp_path.chmod(mode)
            except OSError:
                pass
        os.replace(tmp_path, path)
    except BaseException:
        tmp_path.unlink(missing_ok=True)
        raise
    return path


def atomic_write_text(
    path: Path,
    text: str,
    *,
    encoding: str = "utf-8",
    mode: int | None = None,
) -> Path:
    return atomic_write_bytes(path, text.encode(encoding), mode=mode)


def detect_core_root(installer_root: Path) -> Path | None:
    in_repo = installer_root.parents[1]
    if (in_repo / "apps/server/Cargo.toml").is_file():
        return in_repo
    sibling = installer_root.parent / "AgentCore"
    if (sibling / "apps/server/Cargo.toml").is_file():
        return sibling
    return None


def default_core_version(
    installer_root: Path,
    fallback_workspace_root: Path | None = None,
) -> str:
    core_root = detect_core_root(installer_root)
    if core_root is not None:
        bootstrap_toml = core_root / "crates/core/bootstrap/Cargo.toml"
        if bootstrap_toml.is_file():
            data = tomllib.loads(bootstrap_toml.read_text(encoding="utf-8"))
            ver = data.get("package", {}).get("version")
            if isinstance(ver, str) and ver.strip():
                return ver.strip()
    ws_root = fallback_workspace_root or installer_root
    ws_toml = ws_root / "Cargo.toml"
    data = tomllib.loads(ws_toml.read_text(encoding="utf-8"))
    return str(data["workspace"]["package"]["version"])


def dir_size_bytes(directory: Path) -> int:
    return sum(p.stat().st_size for p in directory.rglob("*") if p.is_file())


def zip_unpacked_bytes(zip_path: Path) -> int:
    with zipfile.ZipFile(zip_path, "r") as zf:
        return sum(info.file_size for info in zf.infolist() if not info.is_dir())


def read_version_from_desktop_zip(desktop_zip: Path) -> str | None:
    with zipfile.ZipFile(desktop_zip, "r") as zf:
        if "release.json" in zf.namelist():
            meta = json.loads(zf.read("release.json").decode("utf-8"))
            ver = meta.get("version")
            if isinstance(ver, str) and ver.strip():
                return ver.strip()
    return None


def find_latest_desktop_zip(
    zip_dir: Path,
    platform_name: str,
    error_cls: type[Exception] = RuntimeError,
) -> Path:
    pattern = f"codeagent-*-{platform_name}.zip"
    matches = sorted(zip_dir.glob(pattern))
    if not matches:
        raise error_cls(f"No {pattern} found in {zip_dir}")
    if len(matches) > 1:
        matches.sort(key=lambda p: p.stat().st_mtime, reverse=True)
    return matches[0]


def is_unix_executable_rel(rel_posix: str) -> bool:
    if rel_posix.startswith("bin/"):
        return True
    return rel_posix.endswith((".sh", ".run")) or rel_posix == "uninstall"


def make_zip_info(arcname: str, *, unix_permissions: bool = False) -> zipfile.ZipInfo:
    info = zipfile.ZipInfo(arcname, date_time=FIXED_ZIP_DATETIME)
    info.compress_type = zipfile.ZIP_DEFLATED
    if unix_permissions:
        info.create_system = 3  # UNIX so permission bits stay intact across extraction hosts
        mode = 0o755 if is_unix_executable_rel(arcname) else 0o644
        info.external_attr = (0o100000 | mode) << 16
    return info


def _copy_stream_counted(src: BinaryIO, dst: BinaryIO, chunk_bytes: int = STREAM_CHUNK_BYTES) -> int:
    total = 0
    while chunk := src.read(chunk_bytes):
        dst.write(chunk)
        total += len(chunk)
    return total


def write_zip_from_directory(
    source_dir: Path,
    dest_zip: Path,
    *,
    unix_permissions: bool = False,
    compresslevel: int = FAST_ZIP_COMPRESSLEVEL,
) -> None:
    """Create a deterministic ZIP from `source_dir` using 1 MiB streaming chunks."""
    dest_zip.parent.mkdir(parents=True, exist_ok=True)
    if dest_zip.exists():
        dest_zip.unlink()
    with zipfile.ZipFile(
        dest_zip,
        "w",
        compression=zipfile.ZIP_DEFLATED,
        compresslevel=compresslevel,
    ) as zf:
        for file_path in sorted(source_dir.rglob("*")):
            if not file_path.is_file():
                continue
            arcname = file_path.relative_to(source_dir).as_posix()
            info = make_zip_info(arcname, unix_permissions=unix_permissions)
            with file_path.open("rb") as src, zf.open(info, "w") as dst:
                shutil.copyfileobj(src, dst, STREAM_CHUNK_BYTES)


def _validate_desktop_member_name(member: str, error_cls: type[Exception]) -> str | None:
    normalized = member.replace("\\", "/")
    if normalized.endswith("/"):
        return None
    rel = PurePosixPath(normalized)
    if (
        normalized.startswith("/")
        or not rel.parts
        or ".." in rel.parts
        or "." in rel.parts
        or ":" in rel.parts[0]
    ):
        raise error_cls(f"Unsafe entry in desktop ZIP: {member}")
    return rel.as_posix()


def stage_core_archive(
    *,
    core_zip: Path,
    version: str,
    profile: str,
    desktop_zip: Path | None,
    core_bin: Path | None,
    tui_bin: Path | None,
    core_arcname: str,
    tui_arcname: str,
    extra_files: Sequence[tuple[str, Path]] = (),
    unix_permissions: bool = False,
    compresslevel: int = FAST_ZIP_COMPRESSLEVEL,
    error_cls: type[Exception] = RuntimeError,
) -> dict[str, object]:
    """Stream `desktop_zip` (or raw `core_bin`/`tui_bin`) directly into `core.zip` without temp disk extraction."""
    core_zip.parent.mkdir(parents=True, exist_ok=True)
    if core_zip.exists():
        core_zip.unlink()

    override_files: list[tuple[str, Path]] = [
        (arcname, src_path) for arcname, src_path in extra_files if src_path.is_file()
    ]
    override_names = {arcname for arcname, _ in override_files}
    written_names: set[str] = set()
    unpacked_bytes = 0

    with zipfile.ZipFile(
        core_zip,
        "w",
        compression=zipfile.ZIP_DEFLATED,
        compresslevel=compresslevel,
    ) as dst_zf:
        if desktop_zip is not None:
            with zipfile.ZipFile(desktop_zip, "r") as src_zf:
                raw_names = src_zf.namelist()
                normalized_entries: list[tuple[str, str]] = []
                seen_members: set[str] = set()
                for raw_member in raw_names:
                    clean_arc = _validate_desktop_member_name(raw_member, error_cls)
                    if clean_arc is None or clean_arc in seen_members:
                        continue
                    seen_members.add(clean_arc)
                    normalized_entries.append((clean_arc, raw_member))

                if core_arcname not in seen_members or tui_arcname not in seen_members:
                    raise error_cls(
                        f"Desktop ZIP {desktop_zip} must contain {core_arcname} and {tui_arcname}"
                    )

                for clean_arc, raw_member in sorted(normalized_entries):
                    if clean_arc in override_names:
                        continue
                    info = make_zip_info(clean_arc, unix_permissions=unix_permissions)
                    with src_zf.open(raw_member, "r") as src, dst_zf.open(info, "w") as dst:
                        unpacked_bytes += _copy_stream_counted(src, dst)
                    written_names.add(clean_arc)
        else:
            if not core_bin or not core_bin.is_file():
                raise error_cls(f"Core binary not found: {core_bin}")
            if not tui_bin or not tui_bin.is_file():
                raise error_cls(f"TUI binary not found: {tui_bin}")
            for arcname, bin_path in ((core_arcname, core_bin), (tui_arcname, tui_bin)):
                info = make_zip_info(arcname, unix_permissions=unix_permissions)
                with bin_path.open("rb") as src, dst_zf.open(info, "w") as dst:
                    unpacked_bytes += _copy_stream_counted(src, dst)
                written_names.add(arcname)

        if "config/default.yaml" not in written_names and "config/default.yaml" not in override_names:
            default_yaml_bytes = (
                f'mode: local\nversion: "{version}"\nprofile: "{profile}"\n'.encode("utf-8")
            )
            info = make_zip_info("config/default.yaml", unix_permissions=unix_permissions)
            with dst_zf.open(info, "w") as dst:
                dst.write(default_yaml_bytes)
            unpacked_bytes += len(default_yaml_bytes)
            written_names.add("config/default.yaml")

        for arcname, src_path in override_files:
            info = make_zip_info(arcname, unix_permissions=unix_permissions)
            with src_path.open("rb") as src, dst_zf.open(info, "w") as dst:
                unpacked_bytes += _copy_stream_counted(src, dst)
            written_names.add(arcname)

    return {
        "id": "core",
        "rel_path": "core.zip",
        "sha256": sha256_file(core_zip),
        "size_bytes": core_zip.stat().st_size,
        "unpacked_bytes": unpacked_bytes,
    }


def stage_profile_components(
    *,
    payload_dir: Path,
    profile_dir: Path,
    profile: str,
    version: str,
    unix_permissions: bool,
    manifest_filter: Callable[[dict], bool] | None = None,
    reserved_ids: dict[str, str] | None = None,
    extra_meta: dict[str, object] | None = None,
    error_cls: type[Exception] = RuntimeError,
) -> list[dict[str, object]]:
    """Stage `*.plugin.json` external components under `payload_dir/components/`."""
    entries: list[dict[str, object]] = []
    seen_ids: set[str] = set()
    reserved = reserved_ids or {}

    for mf in sorted((payload_dir / "plugins").glob("*.plugin.json")):
        parsed = json.loads(mf.read_text(encoding="utf-8-sig"))
        if manifest_filter is not None and not manifest_filter(parsed):
            continue
        for comp in parsed.get("components") or []:
            if manifest_filter is not None and not manifest_filter(comp):
                continue
            comp_id = str(comp.get("id") or "").strip()
            if not comp_id or comp_id in seen_ids:
                continue
            if comp_id in reserved:
                raise error_cls(reserved[comp_id].format(manifest=mf.name))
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
                write_zip_from_directory(
                    profile_comp_dir,
                    dest_zip,
                    unix_permissions=unix_permissions,
                )
            else:
                meta: dict[str, object] = {
                    "component": comp_id,
                    "profile": profile,
                    **(extra_meta or {}),
                    "version": version,
                    "packaged_at": datetime.now(timezone.utc)
                    .isoformat(timespec="seconds")
                    .replace("+00:00", "Z"),
                }
                meta_bytes = (json.dumps(meta, indent=2) + "\n").encode("utf-8")
                unpacked = len(meta_bytes)
                if dest_zip.exists():
                    dest_zip.unlink()
                with zipfile.ZipFile(
                    dest_zip,
                    "w",
                    compression=zipfile.ZIP_DEFLATED,
                    compresslevel=FAST_ZIP_COMPRESSLEVEL,
                ) as zf:
                    info = make_zip_info("component-meta.json", unix_permissions=unix_permissions)
                    with zf.open(info, "w") as dst:
                        dst.write(meta_bytes)

            entries.append(
                {
                    "id": comp_id,
                    "rel_path": rel_zip,
                    "sha256": sha256_file(dest_zip),
                    "size_bytes": dest_zip.stat().st_size,
                    "unpacked_bytes": unpacked,
                }
            )

    return entries
