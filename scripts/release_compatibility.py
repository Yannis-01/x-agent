"""按受信任的发行沿革校验当前版本与真实前一版的兼容性。"""

import argparse
import sqlite3
import subprocess
import sys
import tempfile
import zipfile
from contextlib import contextmanager, nullcontext
from dataclasses import dataclass
from hashlib import sha256
from pathlib import Path
from typing import BinaryIO

from release_assets import (
    DIGEST, MAX_ARCHIVE, MAX_METADATA, MAX_VERIFY_ARCHIVE, ReleaseError, archive_snapshot, canonical,
    core_executable_name, executable_names, inspect_archive, parse_json, publish, reader, require_release_validity,
    stable_version_key, verify_message,
)
from release_build import native_identity
from release_compatibility_protocol import check_protobuf
from release_compatibility_runtime import exercise_runtime, migration_plan
from release_key_transition import (
    KeyTransition, SigningKey, pin_signing_key, transition_message, valid_digest, verify_signing_root,
)


LINEAGE_DOMAIN = b"codeagent.release-lineage.v1\0"


@dataclass(frozen=True)
class ReleaseInput:
    archive: Path
    signature: Path
    public_key: Path


@dataclass(frozen=True)
class ReleaseArtifact:
    snapshot: BinaryIO
    digest: str
    manifest: dict
    signing_key: SigningKey


@contextmanager
def release_artifact(source, *, delivery=False):
    # 验签、清单和实际执行文件都从同一私有快照读取。
    # 候选包将在线交付，沿用下载端预算；前一版可能早于该预算，按离线核验预算读取。
    budget = MAX_ARCHIVE if delivery else MAX_VERIFY_ARCHIVE
    with pin_signing_key(source.public_key) as signing_key, archive_snapshot(source.archive, budget) as (snapshot, payload):
        verify_message(payload, source.signature, signing_key.path)
        manifest = inspect_archive(snapshot)
        if "tui_revision" in manifest:
            raise ReleaseError("Core compatibility gates require a Core release archive")
        if manifest["source_dirty"] or stable_version_key(manifest["version"]) is None:
            raise ReleaseError("compatibility gate requires a clean stable release")
        yield ReleaseArtifact(snapshot, payload[-32:].hex(), manifest, signing_key)


def lineage_message(raw):
    values = parse_json(raw)
    if (not isinstance(values, dict)
            or set(values) != {"format_version", "candidate_sha256", "previous_sha256"}
            or type(values["format_version"]) is not int or values["format_version"] != 1):
        raise ReleaseError("invalid release lineage statement")
    for digest in [values["candidate_sha256"], values["previous_sha256"]]:
        if digest is not None and (not isinstance(digest, str) or not DIGEST.fullmatch(digest)):
            raise ReleaseError("invalid artifact digest in release lineage")
    if values["candidate_sha256"] is None or values["candidate_sha256"] == values["previous_sha256"]:
        raise ReleaseError("release lineage must identify distinct candidate and predecessor")
    return LINEAGE_DOMAIN + sha256(raw).digest()


def validate_lineage(statement, signature, trust_key, candidate, previous):
    with reader(statement) as source:
        raw = source.read(MAX_METADATA + 1)
    verify_message(lineage_message(raw), signature, trust_key)
    relation = parse_json(raw)
    if relation["candidate_sha256"] != candidate.digest:
        raise ReleaseError("signed lineage does not identify the candidate archive")
    if previous is None:
        if relation["previous_sha256"] is not None:
            raise ReleaseError("the authenticated predecessor is required")
        return "first-release"

    old, new = previous.manifest, candidate.manifest
    if relation["previous_sha256"] != previous.digest:
        raise ReleaseError("provided archive is not the authenticated predecessor")
    old_version = stable_version_key(old["version"])
    new_version = stable_version_key(new["version"])
    if (old_version is None or new_version is None or old_version >= new_version
            or old["revision"] == new["revision"] or old["target"] != new["target"]):
        raise ReleaseError("predecessor must be an older stable release built for the same platform")
    if old["files"][core_executable_name(old)] == new["files"][core_executable_name(new)]:
        raise ReleaseError("predecessor reuses the candidate Core executable")
    return "adjacent"


def release_identity(release):
    if release is None:
        return None
    return {key: release.manifest[key] for key in ("version", "revision", "target")} | {
        "sha256": release.digest,
    }


def target_anchor(raw, target):
    """只读取独立发布配置中精确匹配当前 Rust target 的摘要。"""
    anchors = parse_json((raw.strip() or "{}").encode())
    if not isinstance(anchors, dict):
        raise ReleaseError("release archive approvals must be a JSON object")
    for name, digest in anchors.items():
        executable_names(name)
        if not valid_digest(digest):
            raise ReleaseError("release archive approvals must be SHA-256 strings")
    executable_names(target)
    return anchors.get(target)


def verify_previous_anchor(previous, expected):
    if previous is None:
        if expected is not None:
            raise ReleaseError("an official predecessor approval requires the predecessor archive")
        return {}
    # 候选根签名保证本次选择不可篡改，独立摘要才证明该包是正式前一版。
    if not valid_digest(expected):
        raise ReleaseError("adjacent release requires an independently approved official predecessor digest")
    if previous.digest != expected:
        raise ReleaseError("provided archive does not match the official predecessor digest")
    return {"previous_anchor_sha256": expected}


def verify(candidate_source, previous_source, lineage, lineage_signature, output, *,
           transition=None, first_release_sha256=None, expected_previous_sha256=None):
    previous_context = release_artifact(previous_source) if previous_source else nullcontext(None)
    with release_artifact(candidate_source, delivery=True) as candidate, previous_context as previous:
        require_release_validity(candidate.manifest, require_expiry=True)
        if candidate.manifest["format_version"] != 2:
            raise ReleaseError("compatibility gate requires a v2 candidate Core package")
        mode = validate_lineage(lineage, lineage_signature, candidate.signing_key.path, candidate, previous)
        anchor_evidence = verify_previous_anchor(previous, expected_previous_sha256)
        root_evidence = verify_signing_root(candidate, previous, transition, first_release_sha256)
        if candidate.manifest["target"] != native_identity()[1]:
            raise ReleaseError("compatibility checks must run on the candidate's native platform")
        previous_files = previous.manifest["files"] if previous else None
        migrations = migration_plan(previous_files, candidate.manifest["files"]) if previous_files else []
        protocol = check_protobuf(candidate, previous)
        with tempfile.TemporaryDirectory(prefix="codeagent-compatibility-") as temporary:
            checks = exercise_runtime(Path(temporary).resolve(), candidate, previous)
        require_release_validity(candidate.manifest, require_expiry=True)
        result = {
            "format_version": 1, "mode": mode,
            "candidate": release_identity(candidate), "previous": release_identity(previous),
            "migration_versions_added": migrations,
            "protobuf": protocol, "passed": checks,
            **root_evidence,
            **anchor_evidence,
        }
        write_output(output, canonical(result))


def write_output(path, raw):
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=path.parent) as temporary:
        staged = Path(temporary) / "release-report"
        staged.write_bytes(raw)
        publish(staged, path)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="action", required=True)
    request = commands.add_parser("lineage-request", help="prepare the offline Ed25519 signing payload")
    request.add_argument("--lineage", required=True, type=Path)
    request.add_argument("--out", required=True, type=Path)
    transition_request = commands.add_parser("transition-request", help="prepare the predecessor's key-rotation authorization")
    transition_request.add_argument("--transition", required=True, type=Path)
    transition_request.add_argument("--out", required=True, type=Path)
    fingerprint = commands.add_parser("key-fingerprint", help="print the SHA-256 of the Ed25519 public key's canonical SPKI DER")
    fingerprint.add_argument("--public-key", required=True, type=Path)
    gate = commands.add_parser("verify", help="verify and exercise official native release artifacts")
    for role in ("candidate", "previous"):
        for asset in ("archive", "signature", "public-key"):
            gate.add_argument(f"--{role}-{asset}", required=role == "candidate", type=Path)
    gate.add_argument("--lineage", required=True, type=Path)
    gate.add_argument("--lineage-signature", required=True, type=Path)
    gate.add_argument("--trust-transition", type=Path)
    gate.add_argument("--trust-transition-signature", type=Path)
    gate.add_argument("--first-release-sha256")
    gate.add_argument("--expected-previous-sha256", help="official predecessor ZIP digest from an independent release record")
    gate.add_argument("--out", required=True, type=Path)
    options = parser.parse_args(argv)
    try:
        if options.action == "lineage-request":
            with reader(options.lineage) as source:
                write_output(options.out, lineage_message(source.read(MAX_METADATA + 1)))
        elif options.action == "transition-request":
            with reader(options.transition) as source:
                write_output(options.out, transition_message(source.read(MAX_METADATA + 1)))
        elif options.action == "key-fingerprint":
            with pin_signing_key(options.public_key) as signing_key:
                print(signing_key.sha256)
        else:
            candidate = ReleaseInput(options.candidate_archive, options.candidate_signature, options.candidate_public_key)
            previous_fields = (options.previous_archive, options.previous_signature, options.previous_public_key)
            if any(previous_fields) and not all(previous_fields):
                raise ReleaseError("predecessor archive, signature and public key must be supplied together")
            previous = ReleaseInput(*previous_fields) if all(previous_fields) else None
            transition_fields = (options.trust_transition, options.trust_transition_signature)
            if any(transition_fields) and not all(transition_fields):
                raise ReleaseError("signing-key transition statement and signature must be supplied together")
            transition = KeyTransition(*transition_fields) if all(transition_fields) else None
            verify(candidate, previous, options.lineage, options.lineage_signature, options.out,
                   transition=transition, first_release_sha256=options.first_release_sha256,
                   expected_previous_sha256=options.expected_previous_sha256)
    except (OSError, ReleaseError, ValueError, sqlite3.Error, zipfile.BadZipFile, subprocess.SubprocessError) as error:
        print(f"CodeAgent release compatibility failed: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
