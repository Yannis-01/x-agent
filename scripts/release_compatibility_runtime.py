"""使用已验签的发行二进制验证 HTTP v1、SQLite 升级和回滚副本。"""

import os
import re
import secrets
import shutil
import sqlite3
import subprocess
from contextlib import closing, contextmanager
from pathlib import Path
from hashlib import sha384
from queue import Empty, Queue
from threading import Thread
from time import monotonic

from release_assets import CLI_ALIAS, MAX_METADATA, ReleaseError, parse_json, release_bundle
from release_diagnostics import bound_port, stop_service
from release_smoke import smoke_cli_alias


MIGRATION = re.compile(r"migrations/([0-9]{3})_[a-z0-9_]+\.sql")
NATIVE_ENVIRONMENT = frozenset({"SYSTEMROOT", "WINDIR", "TEMP", "TMP", "TMPDIR", "LANG", "LC_ALL"})


def migration_entries(files):
    entries = {}
    for filename, digest in files.items():
        if match := MIGRATION.fullmatch(filename):
            version = int(match[1])
            if version in entries or version == 0:
                raise ReleaseError("duplicate or invalid SQLite migration version")
            entries[version] = (filename, digest)
    if not entries:
        raise ReleaseError("release has no migration history")
    return dict(sorted(entries.items()))


def migration_plan(previous, candidate):
    old = migration_entries(previous)
    new = migration_entries(candidate)
    if list(new.items())[:len(old)] != list(old.items()):
        raise ReleaseError("previous SQLite migrations must remain an identical prefix")
    return list(new)[len(old):]


def migration_checksums(snapshot, manifest):
    with release_bundle(snapshot) as bundle:
        # SQLx 按迁移脚本原文计算 SHA-384。ZIP 校验继续使用自己的 SHA-256。
        return {
            version: sha384(bundle.read(path)).hexdigest()
            for version, (path, _) in migration_entries(manifest["files"]).items()
        }


def verify_database(data_directory, expected):
    database = data_directory / "db/codeagent.sqlite"
    with closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)) as connection:
        if connection.execute("PRAGMA integrity_check").fetchall() != [("ok",)]:
            raise ReleaseError("release compatibility database failed its integrity check")
        rows = connection.execute(
            "SELECT version, lower(hex(checksum)), success FROM _sqlx_migrations ORDER BY version",
        ).fetchall()
    if rows != [(version, digest, 1) for version, digest in expected.items()]:
        raise ReleaseError("runtime SQLite migration history differs from the signed scripts")


@contextmanager
def native_server(server, data_directory, expected_version):
    # 使用临时目录和一次性回环凭据。测试不注册系统服务，也不复用宿主设备凭据。
    environment = {key: value for key, value in os.environ.items() if key.upper() in NATIVE_ENVIRONMENT}
    bearer = secrets.token_hex(32)
    environment["CODEAGENT_BEARER_TOKEN"] = bearer
    with subprocess.Popen(
        [server, "--data-dir", data_directory, "--bind", "127.0.0.1:0"],
        cwd=server.parent, env=environment, stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL, encoding="utf-8",
    ) as process:
        try:
            port = bound_port(process.stdout)
            with (data_directory / "service-status.json").open("rb") as source:
                status = parse_json(source.read(MAX_METADATA + 1))
            if not isinstance(status, dict) or status.get("server_version") != expected_version:
                raise ReleaseError("running Core version does not match the signed release manifest")
            yield {**environment, "CODEAGENT_ADDRESS": f"127.0.0.1:{port}"}
            stop_service(port, bearer)
            if process.wait(timeout=20) != 0:
                raise ReleaseError("release compatibility server did not stop cleanly")
        finally:
            if process.poll() is None:
                process.kill()


def cli(client, environment, *args):
    result = subprocess.run(
        [client, *args], cwd=client.parent, env=environment, stdin=subprocess.DEVNULL,
        capture_output=True, encoding="utf-8", timeout=20, check=False,
    )
    if result.returncode:
        raise ReleaseError(f"release compatibility CLI rejected {' '.join(args[:2])}")
    return [parse_json(line.encode()) for line in result.stdout.splitlines() if line.strip()]


def single(value):
    if len(value) != 1 or not isinstance(value[0], dict):
        raise ReleaseError("unexpected release CLI response")
    return value[0]


def seed_session(client, environment, label):
    created = single(cli(client, environment, "session", "create", f"compat-{label}",
                         f"compat-key-{label}", "workspace-local", label, "default"))
    session = created.get("session_id")
    if not isinstance(session, str) or not session.startswith("session-") or created.get("state") != "Active":
        raise ReleaseError("release compatibility CLI did not create an active session")
    cli(client, environment, "session", "branch", "create", session, f"compat-branch-{label}")
    return session


def read_session(client, environment, session):
    snapshot = single(cli(client, environment, "session", "snapshot", session))
    events = cli(client, environment, "session", "events", session)
    if snapshot.get("session_id") != session or snapshot.get("state") != "Active" or not events:
        raise ReleaseError("release compatibility CLI could not read the durable session")
    for sequence, event in enumerate(events, start=1):
        if (not isinstance(event, dict)
                or event.get("session_id") != session or event.get("sequence") != sequence
                or event.get("durability") != "durable" or event.get("event_version") != 1
                or not event.get("event_id") or not event.get("cursor")):
            raise ReleaseError("invalid persisted Event Envelope or cursor")
    if not any(event.get("event_type") == "BranchCreated" for event in events):
        raise ReleaseError("release compatibility CLI could not replay BranchCreated")
    return [(event["event_id"], event["sequence"], event["cursor"], event["event_type"]) for event in events]


def subscribes_to_branch(event, session, branch, base):
    payload = event.get("payload")
    sequence = event.get("sequence")
    return (
        event.get("session_id") == session and event.get("event_type") == "BranchCreated"
        and event.get("event_version") == 1 and event.get("durability") == "durable"
        and type(sequence) is int and sequence > base and event.get("cursor") == f"{session}:{sequence}"
        and isinstance(payload, dict) and payload.get("branch_id") == branch
    )


def streamed_json(lines, deadline):
    try:
        line = lines.get(timeout=max(0, deadline - monotonic()))
    except Empty as error:
        raise ReleaseError("release CLI did not receive the expected streamed event") from error
    if line is None:
        raise ReleaseError("release CLI subscription closed before the expected event")
    return single([parse_json(line.encode())])


def exercise_event_streams(client, environment, session):
    for transport in ("sse", "ws"):
        with subprocess.Popen(
            [client, "session", "watch", session, transport], cwd=client.parent, env=environment,
            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, encoding="utf-8",
        ) as process:
            lines = Queue()

            def read_lines():
                for line in process.stdout:
                    lines.put(line)
                lines.put(None)

            reader = Thread(target=read_lines, daemon=True)
            reader.start()
            try:
                deadline = monotonic() + 20
                # CLI 只在订阅建立后输出快照。先等快照再制造独立事件，避免把历史回放当作实时通过。
                snapshot = streamed_json(lines, deadline)
                base = snapshot.get("last_sequence")
                if snapshot.get("session_id") != session or type(base) is not int or base < 0:
                    raise ReleaseError("release CLI subscription did not start from the expected snapshot")
                branch = f"{session}-compat-live-{transport}"
                cli(client, environment, "session", "branch", "create", session, branch)
                while not subscribes_to_branch(streamed_json(lines, deadline), session, branch, base):
                    if monotonic() >= deadline:
                        raise ReleaseError(f"release CLI did not receive {transport} BranchCreated")
            finally:
                if process.poll() is None:
                    process.kill()
                process.wait(timeout=5)
                reader.join(timeout=5)


def extract_executables(snapshot, manifest, root):
    suffix = ".exe" if manifest["target"].endswith("-windows-msvc") else ""
    root.mkdir()
    names = ["codeagent-server", "codeagent-client"]
    if f"bin/{CLI_ALIAS}{suffix}" in manifest["files"]:
        names.append(CLI_ALIAS)
    with release_bundle(snapshot) as bundle:
        executables = {}
        for binary in names:
            name = binary + suffix
            dest = root / name
            with bundle.open(f"bin/{name}") as source, dest.open("xb") as output:
                shutil.copyfileobj(source, output)
            dest.chmod(0o700)
            executables[binary] = dest
        return executables


def exercise_runtime(root, candidate, previous):
    current_version = candidate.manifest["version"]
    current = extract_executables(candidate.snapshot, candidate.manifest, root / "candidate")
    current_server, current_client = current["codeagent-server"], current["codeagent-client"]
    cli_checks = []
    if CLI_ALIAS in current:
        smoke_cli_alias(current[CLI_ALIAS], root / "candidate-auth-data", current_version)
        cli_checks.append("candidate-cli-alias")
    candidate_migrations = migration_checksums(candidate.snapshot, candidate.manifest)
    if previous is None:
        data = root / "first-data"
        with native_server(current_server, data, current_version) as environment:
            session = seed_session(current_client, environment, "first")
            read_session(current_client, environment, session)
            exercise_event_streams(current_client, environment, session)
        verify_database(data, candidate_migrations)
        return [*cli_checks, "candidate-http-v1", "candidate-sse-websocket", "candidate-sqlite"]

    earlier = extract_executables(previous.snapshot, previous.manifest, root / "previous")
    previous_server, previous_client = earlier["codeagent-server"], earlier["codeagent-client"]
    previous_version = previous.manifest["version"]
    if CLI_ALIAS in earlier:
        smoke_cli_alias(earlier[CLI_ALIAS], root / "previous-auth-data", previous_version)
        cli_checks.append("previous-cli-alias")
    previous_migrations = migration_checksums(previous.snapshot, previous.manifest)
    before = root / "previous-data"
    with native_server(previous_server, before, previous_version) as environment:
        session = seed_session(previous_client, environment, "previous")
        old_events = read_session(previous_client, environment, session)
        if read_session(current_client, environment, session) != old_events:
            raise ReleaseError("current CLI changed previous-server event identity or cursor")
        new_on_old = seed_session(current_client, environment, "forward")
        read_session(current_client, environment, new_on_old)
        exercise_event_streams(current_client, environment, new_on_old)
    verify_database(before, previous_migrations)

    # 仅升级停机后的独立副本。原版负责重开迁移前副本，避免要求数据库降级。
    upgraded = root / "upgraded-data"
    shutil.copytree(before, upgraded)
    with native_server(current_server, upgraded, current_version) as environment:
        if read_session(previous_client, environment, session) != old_events:
            raise ReleaseError("previous CLI could not replay the upgraded session consistently")
        new = seed_session(previous_client, environment, "backward")
        read_session(current_client, environment, new)
        exercise_event_streams(previous_client, environment, new)
    verify_database(upgraded, candidate_migrations)
    with native_server(previous_server, before, previous_version) as environment:
        if read_session(previous_client, environment, session) != old_events:
            raise ReleaseError("previous server could not replay the pre-upgrade database")
    verify_database(before, previous_migrations)
    return [*cli_checks, "current-client-previous-server", "previous-client-current-server", "cross-version-sse-websocket",
            "sqlite-upgrade", "rollback-pre-upgrade-copy"]
