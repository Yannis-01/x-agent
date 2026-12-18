"""Exercise the migration barrier with local product executables and a disposable primary."""
import argparse
import contextlib
import hashlib
import json
import sqlite3
import subprocess
import tempfile
from pathlib import Path

from check_shared_host_scenarios import Host, require
from check_shared_execution import eventually


def check(exe, previous, root):
    host = Host(exe, root)
    storage = root / "host"
    project = root / "project"
    project.mkdir()
    try:
        client = host.connect()
        host.address, host.token = client["address"], client["token"]
        host.session(project, "upgrade-probe")
    finally:
        (storage / "host.json").write_text('{"host":{"idle_exit_enabled":true,"idle_grace_seconds":0}}')
    eventually(lambda: not json.loads(host.command("status"))["running"], "first host still running")
    db = storage / "db/codeagent.sqlite"
    require(db.exists(), "missing primary")
    with contextlib.closing(sqlite3.connect(db)) as conn:
        # Same schema transition as previous_database() in schema_migration.rs.
        conn.executescript("""
            CREATE TABLE probe(marker TEXT PRIMARY KEY);
            INSERT INTO probe VALUES ('before');
            DELETE FROM _sqlx_migrations WHERE version = 13;
            DELETE FROM schema_migrations WHERE version = '013';
        """)
    (storage / "host.json").write_text('{}')
    broken = storage / "session-profiles.json"
    broken.write_text("{")
    args = ["resident-run", "--disable-update", "--bind", "127.0.0.1:0", "--data-dir", str(storage)]
    with subprocess.Popen([exe, *args], cwd=root, env=host.env, stdin=subprocess.DEVNULL,
                          stdout=subprocess.DEVNULL, stderr=subprocess.PIPE) as child:
        try:
            _, err = child.communicate(timeout=30)
            require(b"invalid session profile bindings" in err, "expected post-migration failure")
            require(child.returncode != 0, "invalid configuration accepted")
        finally:
            if child.poll() is None:
                child.kill()
                child.wait()
    broken.unlink()
    pending = storage / "backups/migration-startup.pending"
    require(pending.exists(), "post-migration failure did not pin backup")
    image = pending.parent / pending.read_text() / "database.sqlite"
    before = [hashlib.sha256(p.read_bytes()).digest() for p in (db, image)]
    for path, expected in ((db, 1), (image, 0)):
        with contextlib.closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)) as conn:
            require(conn.execute("SELECT * FROM probe").fetchall() == [("before",)], "backup lost probe")
            value = conn.execute("SELECT count(*) FROM _sqlx_migrations WHERE version=13").fetchone()
            require(value == (expected,), "incorrect backup generation")
    print("PASS SP-22 schema 12 to 13, pinned pre-migration backup")
    for package in (previous, exe):
        with subprocess.Popen([package, *args], cwd=root, env=host.env, stdin=subprocess.DEVNULL,
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as child:
            try:
                def state():
                    if child.poll() is not None:
                        require(package != exe and child.returncode != 0, "maintenance service exited")
                        return "older package refused startup"
                    view = json.loads(host.command("status"))
                    return view if view.get("phase") == "Maintenance" else None

                view = eventually(state, "no maintenance notice", timeout=20)
                if isinstance(view, dict):
                    require(view["running"] and view["boot_id"], "missing control identity")
                    require(view["migration"]["phase"] == "startup_unconfirmed", "wrong phase")
                    require(Path(view["migration"]["backup"]).samefile(image.parent), "wrong image")
                    require(not host.command("resident-connect", "--data-dir", str(storage), ok=False),
                            "business connection returned credentials")
                    if package == previous:
                        child.terminate()
                        child.wait(timeout=20)
                    else:
                        host.command("stop")
                        require(child.wait(timeout=20) == 0, "maintenance owner could not stop")
                    view = "status readable, no session grant, stop confirmed"
                print("PASS SP-22", package.name, view)
            finally:
                if child.poll() is None:
                    child.kill()
                    child.wait()
        require(pending.exists(), "package bypassed gate")
        require([hashlib.sha256(p.read_bytes()).digest() for p in (db, image)] == before,
                "maintenance changed the primary or its backup")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("exe", type=Path)
    parser.add_argument("previous", type=Path)
    parser.add_argument("--scratch", type=Path, required=True)
    opts = parser.parse_args()
    with tempfile.TemporaryDirectory(dir=opts.scratch) as temp:
        check(opts.exe.resolve(), opts.previous.resolve(), Path(temp))
