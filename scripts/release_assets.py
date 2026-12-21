"""本机发行归档的固定资产、内容清单以及独立 Ed25519 认证。"""

import io
import json
import os
import re
import shutil
import stat
import subprocess
import tarfile
import tempfile
import zipfile
from contextlib import contextmanager, nullcontext
from datetime import datetime, timezone
from hashlib import sha256
from pathlib import Path
from time import time


class ReleaseError(Exception):
    """发行输入、制品或工具检查失败。"""


MANIFEST = "release.json"
ROOT = Path(__file__).resolve().parents[1]
BUILD_TIME_COMMENT = b"CodeAgent-Build-Time: "
LEGACY_BINARIES = ("codeagent-server", "codeagent-client", "codeagent-tui")
UPDATE_TOOLS = ("codeagent-launcher", "codeagent-updater")
# Glob and Grep run the bundled ripgrep. Archives built before it was bundled
# stay valid, so the entry is optional; when present it must match the copy in
# this repository for the archive's target.
VENDORED_RIPGREP = ROOT / "vendor" / "ripgrep"
RIPGREP_PLATFORM_DIR = {
    "x86_64-pc-windows-msvc": "x64-win32",
    "aarch64-pc-windows-msvc": "arm64-win32",
    "x86_64-apple-darwin": "x64-darwin",
    "aarch64-apple-darwin": "arm64-darwin",
    "x86_64-unknown-linux-gnu": "x64-linux",
    "aarch64-unknown-linux-gnu": "arm64-linux",
}
TRUST_ROOTS = "config/plugin-trust-roots.json"
DESCRIPTOR = "proto/codeagent/v1/descriptor.pb"
DESCRIPTOR_HASH = "proto/codeagent/v1/descriptor.sha256"
WORKER_PROTO = "proto/codeagent/v1/worker/worker.proto"
EVENT_SCHEMA = "schemas/codeagent/v1/common/EventEnvelope.schema.json"
REQUIRED = frozenset({"config/default.yaml", TRUST_ROOTS, DESCRIPTOR, DESCRIPTOR_HASH,
                      WORKER_PROTO, EVENT_SCHEMA, "Cargo.lock", "docs/operations-and-delivery.md"})
VERSION_FIELDS = frozenset({"target", "version", "revision", "source_dirty", "rustc"})
TUI_REVISION = "tui_revision"
SIDECAR_REVISION = "sidecar_revision"
CALENDAR_VERSION = re.compile(r"[0-9]+(?:\.[0-9]+){3,6}")
STABLE_SEMVER = re.compile(r"(0|[1-9][0-9]{0,8})\.(0|[1-9][0-9]{0,8})\.(0|[1-9][0-9]{0,8})")
NUMERIC = r"0|[1-9][0-9]*"
PRERELEASE = rf"(?:{NUMERIC}|[0-9]*[A-Za-z-][0-9A-Za-z-]*)"
SEMVER = re.compile(
    rf"({NUMERIC})\.({NUMERIC})\.({NUMERIC})"
    rf"(?:-{PRERELEASE}(?:\.{PRERELEASE})*)?"
    r"(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?"
)
U64_MAX = (1 << 64) - 1
SAFE_NAME = re.compile(r"[A-Za-z0-9_.-]+(?:/[A-Za-z0-9_.-]+)*")
DIGEST = re.compile(r"[a-f0-9]{64}")
MAX_ASSET = 512 * 1024 * 1024
# Match the online updater's download budget so every newly built ZIP can be delivered.
MAX_ARCHIVE = 500 * 1024 * 1024
# Offline verification also reads historical archives that predate the online budget.
MAX_VERIFY_ARCHIVE = 1024 * 1024 * 1024
MAX_METADATA = 1024 * 1024
MAX_ENTRIES = 512
SIGN_DOMAIN = b"codeagent.release-zip.v1\0"
TAR_SIGN_DOMAIN = b"codeagent.release-tar-zst.v1\0"
LINUX_INSTALLER_DOMAINS = {
    "x86_64-unknown-linux-gnu": b"codeagent.release-linux-x64-installer.v1\0",
    "aarch64-unknown-linux-gnu": b"codeagent.release-linux-arm64-installer.v1\0",
}
WINDOWS_INSTALLER_DOMAINS = {
    "x86_64-pc-windows-msvc": b"codeagent.release-windows-installer.v1\0",
    "aarch64-pc-windows-msvc": b"codeagent.release-windows-installer.v1\0",
}
MAX_INSTALLER = 500 * 1024 * 1024
ZSTD_MAGIC = bytes.fromhex("28b52ffd")
MAX_TAR_PAYLOAD = 500 * 1024 * 1024
MAX_TAR_BYTES = MAX_TAR_PAYLOAD + (MAX_ENTRIES + 1) * 2 * tarfile.BLOCKSIZE + tarfile.RECORDSIZE
MAX_ZSTD_WINDOW = 32 * 1024 * 1024
ED25519_SPKI = bytes.fromhex("302a300506032b6570032100")


def canonical(data):
    return (json.dumps(data, ensure_ascii=True, sort_keys=True, separators=(",", ":")) + "\n").encode()


def unique_object(pairs):
    result = dict(pairs)
    if len(result) != len(pairs):
        raise ReleaseError("duplicate JSON field")
    return result


def parse_json(raw):
    if len(raw) > MAX_METADATA:
        raise ReleaseError("release metadata exceeds budget")
    try:
        return json.loads(raw, object_pairs_hook=unique_object)
    except (UnicodeError, ValueError) as error:
        raise ReleaseError("invalid release JSON") from error


def public_roots(raw):
    values = parse_json(raw)
    if not isinstance(values, list) or not 1 <= len(values) <= 32:
        raise ReleaseError("a release requires one or more explicit plugin public keys")
    ids = set()
    for field in values:
        if not isinstance(field, dict) or set(field) != {"key_id", "public_key_hex"}:
            raise ReleaseError("invalid plugin public-key row")
        key_id, public = field["key_id"], field["public_key_hex"]
        if (not isinstance(key_id, str) or not re.fullmatch(r"[a-zA-Z0-9_.-]{1,128}", key_id)
                or key_id in ids or not isinstance(public, str) or not DIGEST.fullmatch(public)):
            raise ReleaseError("invalid plugin public-key identity or encoding")
        ids.add(key_id)
    return canonical(sorted(values, key=lambda field: field["key_id"]))


def executable_names(target, with_update_tools=False, *, format_version=1):
    if not isinstance(target, str) or not re.fullmatch(r"(?:x86_64|aarch64)-(?:pc-windows-msvc|apple-darwin|unknown-linux-gnu)", target):
        raise ReleaseError("release expects a supported native Rust target")
    suffix = ".exe" if target.endswith("-windows-msvc") else ""
    if format_version == 1:
        binaries = LEGACY_BINARIES
    elif format_version == 2:
        binaries = ("codeagent",)
    else:
        raise ReleaseError("unsupported release manifest")
    if with_update_tools:
        binaries += UPDATE_TOOLS
    return {f"bin/{name}{suffix}" for name in binaries}


def core_executable_name(manifest):
    version = manifest["format_version"]
    names = executable_names(manifest["target"], format_version=version)
    if version == 2:
        return next(iter(names))
    return next(name for name in names if Path(name).stem == "codeagent-server")


def ripgrep_name(target):
    """The archive entry that carries the bundled ripgrep for `target`."""
    executable_names(target)
    return "bin/rg.exe" if target.endswith("-windows-msvc") else "bin/rg"


def vendored_ripgrep(target):
    """The ripgrep executable this repository ships for `target`, or None."""
    directory = RIPGREP_PLATFORM_DIR.get(target)
    if directory is None:
        return None
    name = "rg.exe" if target.endswith("-windows-msvc") else "rg"
    path = VENDORED_RIPGREP / directory / name
    return path.read_bytes() if path.is_file() else None


def tui_executable_names(target):
    executable_names(target)
    suffix = ".exe" if target.endswith("-windows-msvc") else ""
    return f"bin/codeagent{suffix}", f"bin/tui/codeagent-tui{suffix}"


def resource_name(name):
    if not isinstance(name, str) or not SAFE_NAME.fullmatch(name):
        return False
    if any(part in {".", ".."} or part.endswith(".") or re.fullmatch(r"(?i)(con|prn|aux|nul|com[1-9]|lpt[1-9])(?:\..*)?", part)
           for part in name.split("/")):
        return False
    return (name in REQUIRED or bool(re.fullmatch(r"migrations/[0-9]{3}_[a-z0-9_]+\.sql", name))
            or name.startswith("proto/codeagent/v1/") and name.endswith(".proto")
            or name.startswith("schemas/codeagent/v1/") and name.endswith(".schema.json")
            or name.startswith("resources/sidecar/") and name.endswith((".ts", ".js", ".mjs", ".json")))


def validate_layout(names, target, *, tui=False, format_version=1, contents=None):
    if tui:
        if len(names) != len(set(names)):
            raise ReleaseError("unexpected, missing, duplicate, or unsafe release entries")
        binaries = set(tui_executable_names(target))
        files = set(names)
        if format_version != 1 or not binaries <= files:
            raise ReleaseError("TUI archives require the product entry and the independent TUI")
        # Desktop packages feed the platform installers, which copy every
        # member next to the product. The bundled ripgrep is therefore allowed
        # here too, under the same rule as a service archive.
        ripgrep = ripgrep_name(target)
        if ripgrep in files:
            shipped = vendored_ripgrep(target)
            if shipped is None or contents is None or contents.get(ripgrep) != shipped:
                raise ReleaseError("the bundled ripgrep does not match the vendored copy for this target")
            binaries = binaries | {ripgrep}
        if any(name not in binaries and not resource_name(name) for name in files):
            raise ReleaseError("unexpected entries in TUI archive")
        return
    binaries = executable_names(target, format_version=format_version)
    tools = executable_names(target, with_update_tools=True, format_version=format_version) - binaries
    expected = REQUIRED | binaries
    files = set(names)
    if files & tools:
        # Bootstrapping requires both tools. Updates may omit the stable tools.
        expected |= tools
    ripgrep = ripgrep_name(target)
    if ripgrep in files:
        # Only the copy this repository ships for the target may be bundled.
        shipped = vendored_ripgrep(target)
        if tui or shipped is None or contents is None or contents.get(ripgrep) != shipped:
            raise ReleaseError("the bundled ripgrep does not match the vendored copy for this target")
        expected = expected | {ripgrep}
    if (len(files) != len(names) or len({name.casefold() for name in files}) != len(files)
            or len(files) > MAX_ENTRIES or not expected <= files
            or not any(name.startswith("migrations/") for name in files)
            or any(name not in expected and not resource_name(name) for name in files)):
        raise ReleaseError("unexpected, missing, duplicate, or unsafe release entries")


def validate_metadata(meta):
    if (
        not isinstance(meta, dict)
        or set(meta) - {TUI_REVISION, SIDECAR_REVISION} != VERSION_FIELDS
    ):
        raise ReleaseError("invalid release identity")
    executable_names(meta["target"])
    if (not valid_release_version(meta["version"])
            or not isinstance(meta["revision"], str) or not re.fullmatch(r"[a-f0-9]{40}", meta["revision"])
            or type(meta["source_dirty"]) is not bool
            or not isinstance(meta["rustc"], str) or not meta["rustc"].startswith("rustc ") or len(meta["rustc"]) > 160):
        raise ReleaseError("invalid release version, revision, or compiler")
    if TUI_REVISION in meta and not (
        isinstance(meta[TUI_REVISION], str) and re.fullmatch(r"[a-f0-9]{40}", meta[TUI_REVISION])
    ):
        raise ReleaseError("invalid TUI source revision")
    if SIDECAR_REVISION in meta and not (
        isinstance(meta[SIDECAR_REVISION], str) and re.fullmatch(r"[a-f0-9]{40}", meta[SIDECAR_REVISION])
    ):
        raise ReleaseError("invalid sidecar source revision")


def valid_release_version(version):
    """Match the local executor's version grammar while retaining the original identity."""
    if not isinstance(version, str) or len(version) > 128:
        return False
    number = version.removeprefix("v")
    first, separator, rest = number.partition("-")
    if separator and first in {"alpha", "prod"}:
        number = rest
    elif separator and rest in {"alpha", "prod"}:
        number = first
    if calendar_version_key(number) is not None:
        return True
    semver = SEMVER.fullmatch(number)
    return semver is not None and max(map(int, semver.groups())) <= U64_MAX


def calendar_version_key(version):
    if not CALENDAR_VERSION.fullmatch(version):
        return None
    fields = tuple(map(int, version.split(".")))
    if 1900 <= fields[1] <= 9999 and max(fields) <= U64_MAX:
        return fields + (0,) * (7 - len(fields))
    return None


def stable_version_key(version):
    """Compare stable releases in the same field order as Core."""
    if not isinstance(version, str) or len(version) > 128:
        return None
    if semver := STABLE_SEMVER.fullmatch(version):
        major, minor, patch = map(int, semver.groups())
        return major, 0, minor, patch, 0, 0, 0
    return calendar_version_key(version)


def hash_stream(stream, maximum, output=None):
    digest = sha256()
    size = 0
    while chunk := stream.read(1024 * 1024):
        size += len(chunk)
        if size > maximum:
            raise ReleaseError("release input exceeds its byte budget")
        digest.update(chunk)
        if output is not None:
            output.write(chunk)
    return digest.hexdigest()


def reader(asset):
    if isinstance(asset, bytes):
        return io.BytesIO(asset)
    asset = Path(asset)
    if asset.is_symlink() or not asset.is_file():
        raise ReleaseError("release payload must be a regular non-link file")
    return asset.open("rb")


def publish(staged, output):
    # 同目录硬链接原子发布且不会覆盖既有制品。失败时临时文件由调用者删除。
    try:
        os.link(staged, output)
    except FileExistsError as error:
        raise ReleaseError("release output already exists") from error


def release_timestamp(value, field):
    if (not isinstance(value, str)
            or not re.fullmatch(r"[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z", value)):
        raise ReleaseError(f"release {field} must use UTC RFC 3339 seconds")
    try:
        return datetime.fromisoformat(value)
    except ValueError as error:
        raise ReleaseError(f"invalid release {field}") from error


def validate_expiration(value, build_time):
    deadline = release_timestamp(value, "expiration")
    if build_time is not None and deadline <= build_time:
        raise ReleaseError("release expiration must be later than its build time")


def require_release_validity(manifest, *, require_expiry=False):
    if "expires_at" not in manifest:
        if require_expiry:
            raise ReleaseError("release candidate is missing a signed expiration")
        return
    if release_timestamp(manifest["expires_at"], "expiration").timestamp() <= time():
        raise ReleaseError("release archive has expired")


def package(output, assets, meta, *, build_time=None, expires_at=None, format_version=1):
    validate_metadata(meta)
    validate_layout(list(assets), meta["target"], tui=TUI_REVISION in meta, format_version=format_version,
                    contents=assets)
    meta = {**meta, "format_version": format_version}
    built = release_timestamp(build_time, "build time") if build_time is not None else None
    if expires_at is not None:
        validate_expiration(expires_at, built)
        meta = {**meta, "expires_at": expires_at}
    output = Path(output)
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output.parent) as temporary:
        staged = Path(temporary, "archive")
        if output.name.lower().endswith(".tar.zst"):
            require_unix_tar(meta["target"])
            write_tar_zst(staged, assets, meta, build_time)
        else:
            write_zip(staged, assets, meta, build_time)
        inspect_archive(staged)
        with staged.open("rb+") as stream:
            os.fsync(stream.fileno())
        publish(staged, output)


def write_zip(staged, assets, meta, build_time):
    with staged.open("w+b") as destination, zipfile.ZipFile(destination, "w", compression=zipfile.ZIP_STORED) as archive:
        hashes = {}
        for name, asset in sorted(assets.items()):
            with archive.open(zip_entry(name), "w") as item, reader(asset) as source:
                hashes[name] = hash_stream(source, min(MAX_ASSET, MAX_ARCHIVE - destination.tell()), item)
        archive.writestr(zip_entry(MANIFEST), canonical({"format_version": 1, **meta, "files": hashes}))
        if build_time is not None:
            # Older workers ignore the authenticated comment.
            archive.comment = BUILD_TIME_COMMENT + build_time.encode("ascii")


class HashingReader:
    def __init__(self, source):
        self.source = source
        self.digest = sha256()

    def read(self, size):
        data = self.source.read(size)
        self.digest.update(data)
        return data


def tar_entry(name, size, mtime=0):
    info = tarfile.TarInfo(name)
    info.mode = asset_mode(name)
    info.size = size
    info.mtime = mtime
    return info


def write_tar_zst(staged, assets, meta, build_time):
    stamp = int(datetime.fromisoformat(build_time).timestamp()) if build_time is not None else 0
    if stamp < 0:
        raise ReleaseError("tar.zst release build time must be at or after the Unix epoch")
    with tempfile.TemporaryFile() as raw:
        with tarfile.open(fileobj=raw, mode="w", format=tarfile.USTAR_FORMAT) as archive:
            hashes = {}
            total = 0
            for name, asset in sorted(assets.items()):
                with reader(asset) as source:
                    size = source.seek(0, os.SEEK_END)
                    total += size
                    if size > member_limit(name) or total > MAX_TAR_PAYLOAD:
                        raise ReleaseError("tar.zst release payload exceeds its byte budget")
                    source.seek(0)
                    hashed = HashingReader(source)
                    archive.addfile(tar_entry(name, size), hashed)
                    hashes[name] = hashed.digest.hexdigest()
            manifest = canonical({"format_version": 1, **meta, "files": hashes})
            if len(manifest) > member_limit(MANIFEST) or total + len(manifest) > MAX_TAR_PAYLOAD:
                raise ReleaseError("tar.zst release payload exceeds its byte budget")
            total += len(manifest)
            archive.addfile(tar_entry(MANIFEST, len(manifest), stamp), io.BytesIO(manifest))
        raw.seek(0)
        with staged.open("xb") as destination:
            subprocess.run([zstd_path(), "-q", "--single-thread", "-3", "-c"],
                           stdin=raw, stdout=destination, check=True)


def asset_mode(name):
    return 0o755 if name.startswith("bin/") else 0o644


def zip_entry(name):
    info = zipfile.ZipInfo(name, date_time=(1980, 1, 1, 0, 0, 0))
    info.create_system = 3
    info.external_attr = (stat.S_IFREG | asset_mode(name)) << 16
    return info


def member_limit(name):
    return MAX_METADATA if name in {MANIFEST, TRUST_ROOTS, DESCRIPTOR_HASH} else MAX_ASSET


def zstd_path():
    if executable := shutil.which("zstd"):
        return executable
    raise ReleaseError("the zstd CLI is required for tar.zst release archives")


def require_unix_tar(target):
    if target.endswith("-windows-msvc"):
        raise ReleaseError("tar.zst releases require a Linux or macOS target")


def signature_domain(stream):
    stream.seek(0)
    magic = stream.read(4)
    stream.seek(0)
    return TAR_SIGN_DOMAIN if magic == ZSTD_MAGIC else SIGN_DOMAIN


@contextmanager
def expanded_tar(stream):
    with tempfile.TemporaryFile() as raw:
        # zstd reads the descriptor directly. Flush any buffered read-ahead before passing it.
        stream.seek(0, os.SEEK_END)
        stream.seek(0)
        with subprocess.Popen([zstd_path(), "-q", "-d", f"-M{MAX_ZSTD_WINDOW}", "-c"],
                              stdin=stream, stdout=subprocess.PIPE) as decoder:
            try:
                hash_stream(decoder.stdout, MAX_TAR_BYTES, raw)
            except BaseException:
                decoder.kill()
                raise
            if decoder.wait() != 0:
                raise ReleaseError("invalid zstd release frame")
        stream.seek(0, os.SEEK_END)
        stream.seek(0)
        raw.seek(0)
        yield raw


def tar_members(raw):
    members = {}
    total = 0
    length = os.fstat(raw.fileno()).st_size
    zero = bytes(tarfile.BLOCKSIZE)
    while True:
        offset = raw.tell()
        header = raw.read(tarfile.BLOCKSIZE)
        if header == zero:
            if (length - offset < 2 * tarfile.BLOCKSIZE or length % tarfile.BLOCKSIZE
                    or any(any(chunk) for chunk in iter(lambda: raw.read(8192), b""))):
                raise ReleaseError("invalid tar.zst release terminator")
            return members
        if (len(header) != tarfile.BLOCKSIZE or header[257:265] != tarfile.POSIX_MAGIC
                or header[156:157] not in (tarfile.REGTYPE, tarfile.AREGTYPE) or len(members) > MAX_ENTRIES):
            raise ReleaseError("unsafe or incomplete tar.zst release member")
        item = tarfile.TarInfo.frombuf(header, "ascii", "strict")
        if (item.linkname or item.mode != asset_mode(item.name) or item.name in members
                or len(item.name) > 240 or not 0 <= item.size <= member_limit(item.name)):
            raise ReleaseError("unsafe or duplicate tar.zst release member")
        if item.name == MANIFEST and not 0 <= item.mtime <= 253402300799:
            raise ReleaseError("invalid tar.zst release build time")
        item.offset_data = raw.tell()
        total += item.size
        end = item.offset_data + ((item.size + tarfile.BLOCKSIZE - 1) // tarfile.BLOCKSIZE) * tarfile.BLOCKSIZE
        if total > MAX_TAR_PAYLOAD or end > length:
            raise ReleaseError("tar.zst release payload exceeds its byte budget")
        members[item.name] = item
        raw.seek(end)


class TarBundle:
    def __init__(self, archive, members):
        self.archive = archive
        self.members = members

    def open(self, name):
        return self.archive.extractfile(self.members[name])

    def read(self, name):
        with self.open(name) as source:
            return source.read()


@contextmanager
def release_bundle(path, maximum=None):
    source = nullcontext(path) if hasattr(path, "read") else reader(path)
    with source as stream:
        is_tar = signature_domain(stream) == TAR_SIGN_DOMAIN
        budget = MAX_TAR_PAYLOAD if is_tar else (maximum or MAX_VERIFY_ARCHIVE)
        if os.fstat(stream.fileno()).st_size > budget:
            raise ReleaseError("release archive exceeds budget")
        if is_tar:
            with expanded_tar(stream) as raw:
                members = tar_members(raw)
                raw.seek(0)
                with tarfile.open(fileobj=raw, mode="r:", encoding="ascii", errors="strict") as archive:
                    yield TarBundle(archive, members)
        else:
            with zipfile.ZipFile(stream) as archive:
                yield archive


def zip_members(archive):
    members = archive.infolist()
    names = [item.filename for item in members]
    if len(names) > MAX_ENTRIES + 1 or len(set(names)) != len(names):
        raise ReleaseError("too many or duplicate release ZIP entries")
    for item in members:
        mode = item.external_attr >> 16
        if (mode != (stat.S_IFREG | asset_mode(item.filename)) or item.file_size > member_limit(item.filename)
                or item.flag_bits & 1 or item.compress_type != zipfile.ZIP_STORED
                or item.orig_filename != item.filename):
            raise ReleaseError("unsafe entry in the release ZIP")
    return names


def inspect_archive(path):
    try:
        with release_bundle(path) as archive:
            is_tar = isinstance(archive, TarBundle)
            names = list(archive.members) if is_tar else zip_members(archive)
            manifest = parse_json(archive.read(MANIFEST))
            if (not isinstance(manifest, dict)
                    or set(manifest) - {"expires_at", TUI_REVISION, SIDECAR_REVISION}
                    != VERSION_FIELDS | {"format_version", "files"}
                    or type(manifest["format_version"]) is not int or manifest["format_version"] not in {1, 2}):
                raise ReleaseError("unsupported release manifest")
            validate_metadata(
                {key: manifest[key] for key in VERSION_FIELDS | {TUI_REVISION, SIDECAR_REVISION} if key in manifest}
            )
            build_time = None
            if is_tar:
                require_unix_tar(manifest["target"])
                build_time = datetime.fromtimestamp(archive.members[MANIFEST].mtime, timezone.utc)
            elif archive.comment.startswith(BUILD_TIME_COMMENT):
                value = archive.comment[len(BUILD_TIME_COMMENT):].decode("ascii")
                build_time = release_timestamp(value, "build time")
            if "expires_at" in manifest:
                validate_expiration(manifest["expires_at"], build_time)
            files = manifest["files"]
            names.remove(MANIFEST)
            is_tui = TUI_REVISION in manifest
            bundled = ripgrep_name(manifest["target"])
            contents = {bundled: archive.read(bundled)} if bundled in names else None
            validate_layout(names, manifest["target"], tui=is_tui, format_version=manifest["format_version"],
                            contents=contents)
            if not isinstance(files, dict) or sorted(files) != sorted(names):
                raise ReleaseError("release manifest does not cover the exact archive contents")
            for name in names:
                with archive.open(name) as item:
                    if files[name] != hash_stream(item, MAX_ASSET):
                        raise ReleaseError("release asset checksum failed")
            if is_tui:
                return manifest
            if archive.read(DESCRIPTOR_HASH).strip() != f"{files[DESCRIPTOR]}  descriptor.pb".encode():
                raise ReleaseError("Protobuf descriptor does not match its repository checksum")
            keys = archive.read(TRUST_ROOTS)
            if public_roots(keys) != keys:
                raise ReleaseError("plugin public keys are not canonical")
            if archive.read("config/default.yaml") != b"{}\n":
                raise ReleaseError("release does not use the built-in default Profile")
            return manifest
    except (tarfile.TarError, zipfile.BadZipFile, ValueError, KeyError, UnicodeError) as error:
        raise ReleaseError("invalid release archive") from error


def openssl_path():
    configured = os.environ.get("CODEAGENT_OPENSSL")
    if configured:
        return configured
    if executable := shutil.which("openssl"):
        return executable
    if os.name == "nt" and (git := shutil.which("git")):
        executable = Path(git).parent.parent / "usr/bin/openssl.exe"
        if executable.is_file():
            return str(executable)
    raise ReleaseError("OpenSSL 3 is required; set CODEAGENT_OPENSSL to its executable")


def crypto(*parameters):
    result = subprocess.run([openssl_path(), *map(str, parameters)], check=False, capture_output=True)
    if result.returncode:
        raise ReleaseError("OpenSSL Ed25519 operation failed")
    return result.stdout


def check_public_key(path):
    der = crypto("pkey", "-pubin", "-in", path, "-outform", "DER")
    if len(der) != 44 or not der.startswith(ED25519_SPKI):
        raise ReleaseError("release verification requires an Ed25519 public key")
    return der


def signing_message(path):
    with reader(Path(path)) as archive:
        return signature_domain(archive) + bytes.fromhex(hash_stream(archive, MAX_VERIFY_ARCHIVE))


def signature_request(archive, output):
    output = Path(output)
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output.parent) as temporary, archive_snapshot(archive) as (snapshot, payload):
        require_release_validity(inspect_archive(snapshot))
        staged = Path(temporary, "message.bin")
        staged.write_bytes(payload)
        publish(staged, output)


def installer_signature_request(installer, target, output):
    windows = target in WINDOWS_INSTALLER_DOMAINS
    domain = (WINDOWS_INSTALLER_DOMAINS if windows else LINUX_INSTALLER_DOMAINS).get(target)
    if domain is None:
        raise ReleaseError("legacy installer signing requires a supported target")
    with reader(Path(installer)) as stream:
        magic = stream.read(4)
        valid = magic.startswith(b"MZ") if windows else (
            len(magic) >= 4 and (magic.startswith(b"#!") or magic == b"\x7fELF"))
        if not valid:
            raise ReleaseError("installer does not match the selected executable format")
        stream.seek(0)
        payload = domain + bytes.fromhex(hash_stream(stream, MAX_INSTALLER))
    output = Path(output)
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output.parent) as temporary:
        staged = Path(temporary, "message.bin")
        staged.write_bytes(payload)
        publish(staged, output)


def sign_archive(archive, private_key, public_key, signature):
    check_public_key(public_key)
    signature = Path(signature)
    signature.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=signature.parent) as temporary, archive_snapshot(archive) as (snapshot, payload):
        require_release_validity(inspect_archive(snapshot))
        message = Path(temporary, "message.bin")
        message.write_bytes(payload)
        result = Path(temporary, "archive.sig")
        crypto("pkeyutl", "-sign", "-rawin", "-inkey", private_key, "-in", message, "-out", result)
        verify_message(payload, result, public_key)
        if signing_message(archive) != payload:
            raise ReleaseError("release archive changed while signing")
        publish(result, signature)


def verify_message(payload, signature, public_key):
    if Path(signature).stat().st_size != 64:
        raise ReleaseError("expected a 64-byte Ed25519 signature")
    check_public_key(public_key)
    with tempfile.TemporaryDirectory() as temporary:
        message = Path(temporary, "message.bin")
        message.write_bytes(payload)
        crypto("pkeyutl", "-verify", "-rawin", "-pubin", "-inkey", public_key, "-in", message, "-sigfile", signature)


@contextmanager
def archive_snapshot(archive, maximum=MAX_VERIFY_ARCHIVE):
    with reader(archive) as source, tempfile.TemporaryFile() as snapshot:
        # 摘要与归档结构使用同一份私有快照，避免本机并发替换输入。
        digest = hash_stream(source, maximum, snapshot)
        yield snapshot, signature_domain(snapshot) + bytes.fromhex(digest)


def verify_archive(archive, signature, public_key, smoke=None):
    # 公钥必须来自发布信任渠道，包内的插件公钥不能认证发行归档本身。
    # 发行验证入口面向在线交付的新制品，沿用下载端的预算。
    with archive_snapshot(archive, MAX_ARCHIVE) as (snapshot, payload):
        verify_message(payload, signature, public_key)
        manifest = inspect_archive(snapshot)
        require_release_validity(manifest)
        if smoke is not None:
            smoke(snapshot, manifest)
            require_release_validity(manifest)
        return manifest
