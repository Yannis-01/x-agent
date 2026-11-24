"""本机发行 ZIP 的固定资产、内容清单以及独立 Ed25519 认证。"""

import io
import json
import os
import re
import shutil
import stat
import subprocess
import tempfile
import zipfile
from contextlib import contextmanager
from hashlib import sha256
from pathlib import Path


class ReleaseError(Exception):
    """发行输入、制品或工具检查失败。"""


MANIFEST = "release.json"
BINARIES = ("codeagent-server", "codeagent-client", "codeagent-tui")
TRUST_ROOTS = "config/plugin-trust-roots.json"
DESCRIPTOR = "proto/codeagent/v1/descriptor.pb"
DESCRIPTOR_HASH = "proto/codeagent/v1/descriptor.sha256"
WORKER_PROTO = "proto/codeagent/v1/worker/worker.proto"
EVENT_SCHEMA = "schemas/codeagent/v1/common/EventEnvelope.schema.json"
REQUIRED = frozenset({"config/default.yaml", TRUST_ROOTS, DESCRIPTOR, DESCRIPTOR_HASH,
                      WORKER_PROTO, EVENT_SCHEMA, "Cargo.lock", "docs/operations-and-delivery.md"})
VERSION_FIELDS = frozenset({"target", "version", "revision", "source_dirty", "rustc"})
SAFE_NAME = re.compile(r"[A-Za-z0-9_.-]+(?:/[A-Za-z0-9_.-]+)*")
DIGEST = re.compile(r"[a-f0-9]{64}")
MAX_ASSET = 512 * 1024 * 1024
MAX_ARCHIVE = 1024 * 1024 * 1024
MAX_METADATA = 1024 * 1024
MAX_ENTRIES = 512
SIGN_DOMAIN = b"codeagent.release-zip.v1\0"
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


def executable_names(target):
    if not isinstance(target, str) or not re.fullmatch(r"(?:x86_64|aarch64)-(?:pc-windows-msvc|apple-darwin|unknown-linux-gnu)", target):
        raise ReleaseError("release expects a supported native Rust target")
    suffix = ".exe" if target.endswith("-windows-msvc") else ""
    return {f"bin/{name}{suffix}" for name in BINARIES}


def resource_name(name):
    if not isinstance(name, str) or not SAFE_NAME.fullmatch(name):
        return False
    if any(part in {".", ".."} or part.endswith(".") or re.fullmatch(r"(?i)(con|prn|aux|nul|com[1-9]|lpt[1-9])(?:\..*)?", part)
           for part in name.split("/")):
        return False
    return (name in REQUIRED or bool(re.fullmatch(r"migrations/[0-9]{3}_[a-z0-9_]+\.sql", name))
            or name.startswith("proto/codeagent/v1/") and name.endswith(".proto")
            or name.startswith("schemas/codeagent/v1/") and name.endswith(".schema.json"))


def validate_layout(names, target):
    expected = REQUIRED | executable_names(target)
    files = set(names)
    if (len(files) != len(names) or len({name.casefold() for name in files}) != len(files)
            or len(files) > MAX_ENTRIES or not expected <= files
            or not any(name.startswith("migrations/") for name in files)
            or any(name not in expected and not resource_name(name) for name in files)):
        raise ReleaseError("unexpected, missing, duplicate, or unsafe release entries")


def validate_metadata(meta):
    if not isinstance(meta, dict) or set(meta) != VERSION_FIELDS:
        raise ReleaseError("invalid release identity")
    executable_names(meta["target"])
    if (not isinstance(meta["version"], str) or not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:[-+][a-zA-Z0-9.+-]+)?", meta["version"])
            or not isinstance(meta["revision"], str) or not re.fullmatch(r"[a-f0-9]{40}", meta["revision"])
            or type(meta["source_dirty"]) is not bool
            or not isinstance(meta["rustc"], str) or not meta["rustc"].startswith("rustc ") or len(meta["rustc"]) > 160):
        raise ReleaseError("invalid release version, revision, or compiler")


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


def package(output, assets, meta):
    validate_metadata(meta)
    validate_layout(list(assets), meta["target"])
    output = Path(output)
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output.parent) as temporary:
        staged = Path(temporary, "archive.zip")
        with staged.open("w+b") as destination, zipfile.ZipFile(destination, "w", compression=zipfile.ZIP_STORED) as archive:
            hashes = {}
            for name, asset in sorted(assets.items()):
                with archive.open(zip_entry(name), "w") as item, reader(asset) as source:
                    hashes[name] = hash_stream(source, min(MAX_ASSET, MAX_ARCHIVE - destination.tell()), item)
            archive.writestr(zip_entry(MANIFEST), canonical({"format_version": 1, **meta, "files": hashes}))
        inspect_archive(staged)
        with staged.open("rb+") as stream:
            os.fsync(stream.fileno())
        publish(staged, output)


def asset_mode(name):
    return 0o755 if name.startswith("bin/") else 0o644


def zip_entry(name):
    info = zipfile.ZipInfo(name, date_time=(1980, 1, 1, 0, 0, 0))
    info.create_system = 3
    info.external_attr = (stat.S_IFREG | asset_mode(name)) << 16
    return info


def inspect_archive(path):
    if (os.fstat(path.fileno()) if hasattr(path, "fileno") else Path(path).stat()).st_size > MAX_ARCHIVE:
        raise ReleaseError("release ZIP exceeds budget")
    try:
        with zipfile.ZipFile(path) as archive:
            members = archive.infolist()
            names = [info.filename for info in members]
            if MANIFEST not in names or len(members) > MAX_ENTRIES + 1 or len(set(names)) != len(names):
                raise ReleaseError("missing manifest or duplicate release entry")
            for item in members:
                mode = item.external_attr >> 16
                maximum = MAX_METADATA if item.filename in {MANIFEST, TRUST_ROOTS, DESCRIPTOR_HASH} else MAX_ASSET
                if (mode != (stat.S_IFREG | asset_mode(item.filename)) or item.file_size > maximum or item.flag_bits & 1
                        or item.compress_type != zipfile.ZIP_STORED or item.orig_filename != item.filename):
                    raise ReleaseError("unsafe entry in the release ZIP")
            manifest = parse_json(archive.read(MANIFEST))
            if (not isinstance(manifest, dict) or set(manifest) != VERSION_FIELDS | {"format_version", "files"}
                    or type(manifest["format_version"]) is not int or manifest["format_version"] != 1):
                raise ReleaseError("unsupported release manifest")
            validate_metadata({key: manifest[key] for key in VERSION_FIELDS})
            files = manifest["files"]
            names.remove(MANIFEST)
            validate_layout(names, manifest["target"])
            if not isinstance(files, dict) or sorted(files) != sorted(names):
                raise ReleaseError("release manifest does not cover the exact archive contents")
            for name in names:
                with archive.open(name) as item:
                    if files[name] != hash_stream(item, MAX_ASSET):
                        raise ReleaseError("release asset checksum failed")
            if archive.read(DESCRIPTOR_HASH).strip() != f"{files[DESCRIPTOR]}  descriptor.pb".encode():
                raise ReleaseError("Protobuf descriptor does not match its repository checksum")
            keys = archive.read(TRUST_ROOTS)
            if public_roots(keys) != keys:
                raise ReleaseError("plugin public keys are not canonical")
            if archive.read("config/default.yaml") != b"{}\n":
                raise ReleaseError("release does not use the built-in default Profile")
            return manifest
    except (zipfile.BadZipFile, ValueError, KeyError, UnicodeError) as error:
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
        return SIGN_DOMAIN + bytes.fromhex(hash_stream(archive, MAX_ARCHIVE))


def signature_request(archive, output):
    output = Path(output)
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output.parent) as temporary, archive_snapshot(archive) as (snapshot, payload):
        inspect_archive(snapshot)
        staged = Path(temporary, "message.bin")
        staged.write_bytes(payload)
        publish(staged, output)


def sign_archive(archive, private_key, public_key, signature):
    check_public_key(public_key)
    signature = Path(signature)
    signature.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=signature.parent) as temporary, archive_snapshot(archive) as (snapshot, payload):
        inspect_archive(snapshot)
        message = Path(temporary, "message.bin")
        message.write_bytes(payload)
        result = Path(temporary, "archive.sig")
        crypto("pkeyutl", "-sign", "-rawin", "-inkey", private_key, "-in", message, "-out", result)
        verify_message(payload, result, public_key)
        if signing_message(archive) != payload:
            raise ReleaseError("release ZIP changed while signing")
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
def archive_snapshot(archive):
    with reader(archive) as source, tempfile.TemporaryFile() as snapshot:
        # 摘要与归档结构使用同一份私有快照，避免本机并发替换输入。
        digest = hash_stream(source, MAX_ARCHIVE, snapshot)
        snapshot.seek(0)
        yield snapshot, SIGN_DOMAIN + bytes.fromhex(digest)


def verify_archive(archive, signature, public_key, smoke=None):
    # 公钥必须来自发布信任渠道，包内的插件公钥不能认证发行 ZIP 本身。
    with archive_snapshot(archive) as (snapshot, payload):
        verify_message(payload, signature, public_key)
        manifest = inspect_archive(snapshot)
        if smoke is not None:
            smoke(snapshot, manifest)
        return manifest
