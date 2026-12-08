"""使用已验签的发行二进制验证当前 HTTP、SQLite 升级和回滚副本。"""

import http.client
import os
import re
import secrets
import shutil
import sqlite3
import subprocess
from contextlib import closing, contextmanager
from pathlib import Path
from hashlib import sha384
from time import monotonic, sleep

from release_assets import MAX_METADATA, ReleaseError, core_executable_name, parse_json, release_bundle
from release_diagnostics import bound_port, loopback_request, stop_service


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
        cwd=data_directory.parent, env=environment, stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL, encoding="utf-8",
    ) as process:
        try:
            port = bound_port(process.stdout)
            with (data_directory / "service-status.json").open("rb") as source:
                status = parse_json(source.read(MAX_METADATA + 1))
            if not isinstance(status, dict) or status.get("server_version") != expected_version:
                raise ReleaseError("running Core version does not match the signed release manifest")
            yield port, bearer
            stop_service(port, bearer)
            if process.wait(timeout=20) != 0:
                raise ReleaseError("release compatibility server did not stop cleanly")
        finally:
            if process.poll() is None:
                process.kill()


def extract_core(release, root):
    archive_name = core_executable_name(release.manifest)
    root.mkdir()
    destination = root / Path(archive_name).name
    with release_bundle(release.snapshot) as bundle, bundle.open(archive_name) as source:
        with destination.open("xb") as output:
            shutil.copyfileobj(source, output)
    destination.chmod(0o700)
    return destination


def require_ready(port, bearer):
    status = parse_json(loopback_request(port, bearer, "GET", "/api/v1/status", 200))
    if not isinstance(status, dict) or status.get("status") != "ready" or status.get("can_stop") is not True:
        raise ReleaseError("release Core did not expose authenticated ready status")


def create_session(port, bearer, api, title, *, allow_missing=False):
    raw = loopback_request(port, bearer, "POST", f"{api}/session", 200, {"title": title},
                           allow_missing=allow_missing)
    if raw is None:
        return None
    created = parse_json(raw)
    session = created.get("id") if isinstance(created, dict) else None
    if not isinstance(session, str) or re.fullmatch(r"[A-Za-z0-9_-]{1,128}", session) is None:
        raise ReleaseError("release Core did not create a session with a valid ID")
    if created.get("title") != title:
        raise ReleaseError("release Core returned an unexpected session title")
    return session


def read_session(port, bearer, api, session, title, *, settling=False):
    # The session-meta plugin publishes the custom title asynchronously after creation.
    deadline = monotonic() + (5 if settling else 0)
    while True:
        value = parse_json(loopback_request(port, bearer, "GET", f"{api}/session/{session}", 200))
        if not isinstance(value, dict) or value.get("id") != session:
            raise ReleaseError("release Core could not read the persisted session")
        if value.get("title") == title:
            return
        if monotonic() >= deadline:
            raise ReleaseError("release Core did not persist the expected session title")
        sleep(0.05)


def await_event(stream, deadline, event_type, session=None):
    match = False
    expected = event_type.encode()
    while monotonic() < deadline:
        line = stream.readline(MAX_METADATA + 1)
        if not line or len(line) > MAX_METADATA:
            break
        if line.startswith(b"event:"):
            match = line.removeprefix(b"event:").strip() == expected
        elif not line.strip():
            match = False
        elif match and line.startswith(b"data:"):
            event = parse_json(line.removeprefix(b"data:").strip())
            if not isinstance(event, dict):
                break
            properties = event.get("properties")
            if session is None or (event.get("type") == event_type
                                   and isinstance(properties, dict) and properties.get("sessionID") == session):
                return event
    raise ReleaseError(f"release Core did not deliver {event_type} over SSE")


def exercise_candidate(port, bearer):
    require_ready(port, bearer)
    with closing(http.client.HTTPConnection("127.0.0.1", port, timeout=5)) as connection:
        connection.request("GET", "/api/v2/event", headers={
            "Authorization": f"Bearer {bearer}", "Accept": "text/event-stream",
        })
        with connection.getresponse() as stream:
            if stream.status != 200 or stream.headers.get_content_type() != "text/event-stream":
                raise ReleaseError("release Core did not open the v2 event stream")
            deadline = monotonic() + 15
            connected = await_event(stream, deadline, "server.connected")
            if not isinstance(connected.get("epoch"), str) or not connected["epoch"]:
                raise ReleaseError("release Core event stream did not identify its epoch")
            title = "Candidate release verification"
            session = create_session(port, bearer, "/api/v2", title)
            await_event(stream, deadline, "session.created", session)
    read_session(port, bearer, "/api/v2", session, title, settling=True)
    return session, title


def exercise_runtime(root, candidate, previous):
    current_core = extract_core(candidate, root / "candidate")
    current_version = candidate.manifest["version"]
    candidate_migrations = migration_checksums(candidate.snapshot, candidate.manifest)
    checks = ["candidate-http-v2", "candidate-sse", "candidate-session-restart", "candidate-sqlite"]
    data = root / "candidate-data"

    previous_session = None
    if previous is not None:
        previous_core = extract_core(previous, root / "previous")
        previous_version = previous.manifest["version"]
        previous_migrations = migration_checksums(previous.snapshot, previous.manifest)
        before = root / "previous-data"
        previous_title = "Predecessor release verification"
        with native_server(previous_core, before, previous_version) as (port, bearer):
            require_ready(port, bearer)
            # Earlier packages can be older than the singular session API. Their signed
            # migration history and the original data copy are still exercised.
            previous_session = create_session(port, bearer, "/api/v1", previous_title,
                                              allow_missing=previous.manifest["format_version"] == 1)
            if previous_session is not None:
                read_session(port, bearer, "/api/v1", previous_session, previous_title, settling=True)
        verify_database(before, previous_migrations)
        shutil.copytree(before, data)

    with native_server(current_core, data, current_version) as (port, bearer):
        if previous_session is not None:
            read_session(port, bearer, "/api/v2", previous_session, previous_title)
        session, title = exercise_candidate(port, bearer)
    verify_database(data, candidate_migrations)
    with native_server(current_core, data, current_version) as (port, bearer):
        read_session(port, bearer, "/api/v2", session, title)

    if previous is not None:
        with native_server(previous_core, before, previous_version) as (port, bearer):
            require_ready(port, bearer)
            if previous_session is not None:
                read_session(port, bearer, "/api/v1", previous_session, previous_title)
        verify_database(before, previous_migrations)
        checks += ["sqlite-upgrade", "rollback-pre-upgrade-copy"]
        if previous_session is not None:
            checks.append("predecessor-session-preserved")
    return checks
