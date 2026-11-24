"""以发行根身份验证相邻制品的换根授权。"""

import re
import tempfile
from contextlib import contextmanager
from dataclasses import dataclass
from hashlib import sha256
from pathlib import Path

from release_assets import (
    DIGEST, MAX_METADATA, ReleaseError, check_public_key, executable_names, parse_json, reader,
    verify_message,
)


TRANSITION_DOMAIN = b"codeagent.release-key-transition.v1\0"
STABLE_VERSION = re.compile(r"(0|[1-9][0-9]{0,8})\.(0|[1-9][0-9]{0,8})\.(0|[1-9][0-9]{0,8})")
MAX_PUBLIC_KEY = 4096


@dataclass(frozen=True)
class SigningKey:
    path: Path
    sha256: str


@dataclass(frozen=True)
class KeyTransition:
    statement: Path
    signature: Path


@contextmanager
def pin_signing_key(public_key):
    # 后续 ZIP、沿革和换根验签共用同一份公钥，避免安装输入在步骤间切换。
    with reader(public_key) as source:
        raw = source.read(MAX_PUBLIC_KEY + 1)
    if not 1 <= len(raw) <= MAX_PUBLIC_KEY:
        raise ReleaseError("release public key exceeds its allowed size")
    with tempfile.TemporaryDirectory(prefix="codeagent-release-key-") as temporary:
        snapshot = Path(temporary) / "signing-key"
        snapshot.write_bytes(raw)
        yield SigningKey(snapshot, sha256(check_public_key(snapshot)).hexdigest())


def transition_message(raw):
    data = parse_json(raw)
    if (not isinstance(data, dict)
            or set(data) != {"format_version", "target", "previous", "candidate"}
            or type(data["format_version"]) is not int or data["format_version"] != 1):
        raise ReleaseError("invalid signing-key transition")
    executable_names(data["target"])
    for identity in [data["previous"], data["candidate"]]:
        if (not isinstance(identity, dict)
                or set(identity) != {"version", "archive_sha256", "signing_key_sha256"}
                or not isinstance(identity["version"], str)
                or not STABLE_VERSION.fullmatch(identity["version"])
                or not valid_digest(identity["archive_sha256"])
                or not valid_digest(identity["signing_key_sha256"])):
            raise ReleaseError("invalid release identity in signing-key transition")
    if (data["previous"]["archive_sha256"] == data["candidate"]["archive_sha256"]
            or data["previous"]["signing_key_sha256"] == data["candidate"]["signing_key_sha256"]):
        raise ReleaseError("signing-key transition requires distinct releases and keys")
    return TRANSITION_DOMAIN + sha256(raw).digest()


def valid_digest(value):
    return isinstance(value, str) and DIGEST.fullmatch(value) is not None


def verify_signing_root(candidate, previous, transition, first_release_sha256):
    if previous is None:
        # 候选自己的首次发行声明不能把缺失的前一版变成可信起点。
        if transition is not None or not valid_digest(first_release_sha256) or candidate.digest != first_release_sha256:
            raise ReleaseError("first release must match an independently approved archive digest")
        return {"signing_root": "bootstrap", "candidate_signing_key_sha256": candidate.signing_key.sha256}
    if first_release_sha256 is not None:
        raise ReleaseError("first release authorization cannot be used with a predecessor")
    report = {
        "candidate_signing_key_sha256": candidate.signing_key.sha256,
        "previous_signing_key_sha256": previous.signing_key.sha256,
    }
    if previous.signing_key.sha256 == candidate.signing_key.sha256:
        if transition is not None:
            raise ReleaseError("a signing-key transition is not accepted for the same release root")
        return report | {"signing_root": "unchanged"}
    if transition is None:
        raise ReleaseError("signing-key transition authorized by the predecessor is required")
    with reader(transition.statement) as source:
        raw = source.read(MAX_METADATA + 1)
    payload = transition_message(raw)
    try:
        verify_message(payload, transition.signature, previous.signing_key.path)
    except ReleaseError as error:
        raise ReleaseError("signing-key transition was not authorized by the previous release key") from error
    expected = {
        "format_version": 1, "target": candidate.manifest["target"],
        "previous": transition_identity(previous),
        "candidate": transition_identity(candidate),
    }
    if parse_json(raw) != expected:
        raise ReleaseError("signing-key transition does not bind the exact release archives and signing keys")
    return report | {"signing_root": "rotated", "transition_sha256": sha256(raw).hexdigest()}


def transition_identity(artifact):
    return {
        "version": artifact.manifest["version"],
        "archive_sha256": artifact.digest,
        "signing_key_sha256": artifact.signing_key.sha256,
    }
