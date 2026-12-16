"""Exercise a real upgrade at a tool boundary using only a fresh local fixture.

Interrupt our restart helper immediately after commit and start a replacement
with the same explicit loopback provider. Neither model calls nor tool effects
are allowed to repeat across the two processes.
"""
import argparse
import contextlib
import json
import sqlite3
import subprocess
import time
from pathlib import Path

from check_shared_execution import temporary_project, Model, SHELL_TOOL, Session, eventually, fixture, require


def request_tool(session, model):
    host = session.host
    body = session.body("input-tool")
    body["allowed_tools"] = [SHELL_TOOL]
    host.request(session.prompt, body, expect=(202,))
    marker, release = model.take()
    require(marker == "input-tool", "unexpected first prompt")
    release.set()

    def approval():
        rows = host.request("/api/v2/permission" + session.query)
        return next((row for row in rows if row.get("sessionID") == session.sid), None)

    return eventually(approval, "missing approval", 18)


def start_tool(session, model):
    row = request_tool(session, model)
    host = session.host
    host.request("/api/v2/permission/" + row["id"] + "/reply" + session.query,
                 {"reply": "once"}, expect=(200, 204))
    eventually((session.project / "sp-start").exists, "approved tool did not start", 15)


def revoke_while_pending(session, model):
    host = session.host
    original = host.connect()
    host.request("/api/v2/web/start" + session.query, {})

    def pair():
        device, nonce = host.command("host", "web-code").decode().strip().split("|")
        web = {"Origin": "http://" + host.address}
        grant = host.request("/api/v1/auth/browser/redeem", {"device_id": device, "nonce": nonce},
                             auth=False, headers=web)
        return {**web, "Authorization": "Bearer " + grant["token"], "X-CodeAgent-CSRF": grant["csrf_token"]}

    browser = pair()
    host.request("/api/v1/auth/logout", {}, auth=False, headers=browser, expect=(204,))
    host.request(session.path + "/message" + session.query, auth=False, headers=browser, expect=(401, 403))
    require(host.connect()["token"] == original["token"], "browser logout rotated a native credential")
    independent = pair()
    next_project = host.root / "after-logout"
    next_project.mkdir()
    source = Session(host, next_project, "paired source")
    item = host.request("/api/v2/work-items" + source.query,
                        {"source_session": source.sid, "title": "before rotation"})
    row = request_tool(session, model)
    host.request("/api/v1/auth/logout", {}, expect=(204,))
    host.request("/api/v1/host/status", expect=(401, 403))
    fresh = host.connect()
    require(fresh["instance_id"] == original["instance_id"] and fresh["token"] != original["token"],
            "resident did not rotate the revoked grant in place")
    host.token = fresh["token"]
    host.request(session.path + "/message" + session.query, auth=False, headers=independent)
    host.request(session.path + "/message" + session.query, auth=False, headers=browser, expect=(401, 403))
    host.request("/api/v2/permission/" + row["id"] + "/reply" + session.query,
                 {"reply": "once"}, expect=(200, 204, 409, 410))
    eventually(lambda: not session.target(), "revoked task did not settle")
    require(not (session.project / "sp-start").exists(), "new approval revived a revoked task")
    require(model.seen == ["input-tool"], "revoked task made another model request")
    new_session = Session(host, next_project, "fresh resident")
    new_session.submit("input-fresh")
    marker, release = model.take()
    require(marker == "input-fresh", "fresh authenticated session did not start")
    release.set()
    eventually(lambda: "reply-input-fresh" in new_session.history(), "new session did not settle")
    stale = {"Authorization": "Bearer " + original["token"]}
    host.request("/api/v1/host/status", auth=False, headers=stale, expect=(401, 403))
    print("PASS SP-13/18 native logout, fresh discovery, original token and pending tool stay revoked", flush=True)

    work = "/api/v2/work-items/" + item["id"]
    prompt = "/api/v2/session/" + item["session_id"] + "/prompt_async" + source.query

    def submit(activation, name, statuses):
        headers = {"X-CodeAgent-Activation": activation, "Idempotency-Key": name}
        body = {"queued": True, "parts": [{"type": "text", "text": name}]}
        return host.request(prompt, body, headers=headers, expect=statuses)

    submit(item["activation"], "input-stale", (403, 409))
    updated = host.request(work + "/takeover" + source.query,
                           {"session_id": item["session_id"], "revision": item["revision"]})
    require(updated["revision"] == item["revision"] + 1 and updated["activation"] != item["activation"],
            "takeover reused the retired activation")
    submit(item["activation"], "input-still-stale", (403, 409))
    submit(updated["activation"], "input-managed", (202,))
    marker, release = model.take()
    require(marker == "input-managed", "a stale activation reached the provider")
    release.set()
    eventually(lambda: host.request(work + source.query)["execution"]["phase"] == "finished",
               "new activation did not finish")
    require(model.seen == ["input-tool", "input-fresh", "input-managed"], "unexpected provider calls")
    print("PASS SP-40 rotated native token, explicit takeover, both stale dispatches refused, new task completed")


PARTIAL = ("草稿🌱" + "跨端进度" * 40) * 8


def start_mixed(session, model):
    host = session.host
    waiting = host.root / "waiting"
    waiting.mkdir()
    pending = Session(host, waiting, "awaiting decision")
    row = request_tool(pending, model)
    inference = Session(host, session.project, "model in flight")
    start_tool(session, model)
    prompt = "input-stream" if model.streaming else "input-busy"
    inference.submit(prompt)
    marker, finish_inference = model.take()
    require(marker == prompt, "missing in-flight model")
    if model.streaming:
        def has_draft():
            progress = host.request(inference.path + "/progress" + inference.query)
            return progress["draft"] and "".join(p["text"] for p in progress["draft"]["parts"]) == PARTIAL
        eventually(has_draft, "upgrade did not intersect the stream")
    return pending, row, inference, finish_inference


def withdraw_mixed(session, model, initial):
    pending, row, inference, finish_inference = start_mixed(session, model)
    waiting = pending.project
    host = session.host
    database = host.root / "host" / "execution-recovery.db"
    require(database.is_file() and not database.is_symlink(), "missing private journal")
    with contextlib.closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)) as db:
        with subprocess.Popen([host.exe, "host", "restart"], cwd=host.root, env=host.env,
                              stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                              stderr=subprocess.DEVNULL) as helper:
            try:
                eventually(lambda: host.request("/api/v1/host/status").get("phase") == "Draining",
                           "no handoff requested", 8)
                require(not (session.project / "sp-finish").exists(), "tool finished before drain")
                eventually(lambda: db.execute("""
                    SELECT 1 FROM inputs WHERE session=? AND phase='parked' AND attempt=1
                """, (session.sid,)).fetchone(), "tool did not park at a safe boundary", 15)
                require(helper.poll() is None and model.calls.empty(), "early release or unsafe transfer")
                require(not db.execute("SELECT 1 FROM handoff_decision WHERE committed=1").fetchone(),
                        "pending approval or inference transferred")
            finally:
                if helper.poll() is None:
                    helper.terminate()
                    helper.wait(timeout=10)
        eventually(lambda: host.request("/api/v1/host/status").get("phase") == "Serving",
                   "old owner unavailable after helper withdrawal")
        require(host.connect()["instance_id"] == initial["instance_id"], "unexpected reboot")
        finish_inference.set()
        marker, finish_tool = model.take()
        require(marker == "input-tool", "parked tool did not continue")
        finish_tool.set()
        eventually(lambda: "reply-input-busy" in inference.history(), "lost running model")
        eventually(lambda: "reply-input-tool" in session.history(), "lost parked task")
        current = host.request("/api/v2/permission" + pending.query)
        require([r["id"] for r in current if r.get("sessionID") == pending.sid] == [row["id"]],
                "original pending request was lost or repeated")
        host.request("/api/v2/permission/" + row["id"] + "/reply" + pending.query,
                     {"reply": "once"}, expect=(200, 204))
        marker, finish_pending = model.take()
        require(marker == "input-tool", "old approval did not resume")
        finish_pending.set()
        eventually(lambda: "reply-input-tool" in pending.history(), "lost pending task")
        for directory in (waiting, session.project):
            require((directory / "sp-finish").read_text().splitlines() == ["done"],
                    "lost or duplicate effect after handoff withdrawal")
        require(model.seen == ["input-tool", "input-tool", "input-busy", "input-tool", "input-tool"],
                "retry or model call lost " + repr(model.seen))
        require(db.execute("SELECT count(*) FROM inputs WHERE attempt=1").fetchone()[0] == 3,
                "unexpected attempt after withdrawn upgrade")
    print("PASS SP-16 pending approval, running tool and model, reversible handoff, no repeated effects")


REISSUE_CHOICES = {"pending": "once", "pending-reject": "reject", "pending-abort": "abort"}


def settle_reissued(pending, old, choice):
    host = pending.host

    def restored():
        rows = [row for row in host.request("/api/v2/permission" + pending.query)
                if row.get("sessionID") == pending.sid]
        require(len(rows) <= 1, "duplicate approval after restart")
        return rows and rows[0]

    row = eventually(restored, "approval did not transfer to the replacement", 18)
    require(row["id"] != old["id"], "old approval token survived restart")
    for field in ("permission", "patterns"):
        require(row.get(field) == old.get(field), "approval changed " + field)
    host.request("/api/v2/permission/" + old["id"] + "/reply" + pending.query,
                 {"reply": "once"}, expect=(400, 404, 409, 410))
    require(restored()["id"] == row["id"], "stale approval consumed the new request")
    require(not (pending.project / "sp-start").exists(), "resumed tool raced approval")
    with contextlib.closing(sqlite3.connect((host.root / "host" / "execution-recovery.db").as_uri()
                                           + "?mode=ro", uri=True)) as db:
        evidence = db.execute("SELECT attempt,state FROM evidence WHERE session=? ORDER BY attempt",
                              (pending.sid,)).fetchall()
        require(evidence == [(1, "not_executed"), (2, "awaiting")],
                "pending approval evidence " + repr(evidence))
    reply = "/api/v2/permission/" + row["id"] + "/reply" + pending.query
    if choice == "abort":
        run = pending.target()
        require(run, "no current attempt to abort")
        require(host.request(pending.path + "/abort" + pending.query, {},
                             headers={"X-CodeAgent-Expected-Run": run}),
                "the replacement refused the targeted abort")
        eventually(lambda: not pending.target() and not restored(), "abort left an active permission")
    else:
        host.request(reply, {"reply": choice}, expect=(200, 204))
    if choice != "once":
        host.request(reply, {"reply": "once"}, expect=(400, 404, 409, 410))


def finish_mixed(session, model, pending, inference, choice):
    continuations = 1 if choice == "abort" else 2
    for _ in range(continuations):
        marker, release = model.take()
        require(marker == "input-tool", "non-tool continuation after drain")
        release.set()
    resumed = (session,) if choice == "abort" else (session, pending)
    for target in resumed:
        eventually(lambda: "reply-input-tool" in target.history(), "lost tool continuation")
        history = target.history()
        require(history.count("input-tool") == history.count("reply-input-tool") == 1,
                "duplicate input or reply in " + target.sid)
    written = (session, pending) if choice == "once" else (session,)
    for target in written:
        for file, value in (("sp-start", "begin"), ("sp-finish", "done")):
            require((target.project / file).read_text().splitlines() == [value],
                    "tool execution was missing or repeated")
    if choice != "once":
        require(not any((pending.project / name).exists() for name in ("sp-start", "sp-finish")),
                "a refused permission caused a physical effect")
        eventually(lambda: not pending.target(), "refused approval did not settle")
        if choice == "abort":
            history = pending.history()
            require(history.count("input-tool") == 1 and "reply-input-tool" not in history,
                    "cancelled approval made another model request")
        with contextlib.closing(sqlite3.connect((session.host.root / "host" / "execution-recovery.db").as_uri()
                                               + "?mode=ro", uri=True)) as db:
            evidence = db.execute("SELECT attempt,state FROM evidence WHERE session=? ORDER BY attempt",
                                  (pending.sid,)).fetchall()
            require(evidence == [(1, "not_executed"), (2, "not_executed")],
                    "unexpected evidence after refusal " + repr(evidence))
            phase = db.execute("SELECT phase FROM inputs WHERE session=?", (pending.sid,)).fetchone()
            expected_phase = "cancelled" if choice == "abort" else "finished"
            require(phase == (expected_phase,), "unexpected refusal phase " + repr(phase))
    answer = PARTIAL + "末帧完成" if model.streaming else "reply-input-busy"
    require(inference.history().count(answer) == 1 and PARTIAL not in inference.history(),
            "lost or replayed inference")
    expected = ["input-tool"] * (2 + continuations)
    if not model.streaming:
        expected.insert(2, "input-busy")
    require(model.seen == expected,
            "wrong dispatch count " + repr(model.seen))
    require(not any(row.get("sessionID") == pending.sid for row in
                    session.host.request("/api/v2/permission" + pending.query)),
            "consumed approval was offered again")
    label = (f"fresh approval {choice}, stale reply refused, 8 streamed UTF-8 fragments"
             if model.streaming else "approved while draining, both tool checkpoints resumed")
    print(f"PASS SP-16 {label}, 3 sessions, {3 + continuations} model calls, "
          f"{len(written)} tool execution(s) wrote files")


def committed_handoff(session, child, mixed=None, keep_pending=False):
    host = session.host
    database = host.root / "host" / "execution-recovery.db"
    require(database.is_file() and not database.is_symlink(), "missing private journal")
    with contextlib.closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True, timeout=2)) as db:
        with subprocess.Popen([host.exe, "host", "restart"], cwd=host.root, env=host.env,
                              stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                              stderr=subprocess.DEVNULL) as helper:
            try:
                eventually(lambda: host.request("/api/v1/host/status").get("phase") == "Draining",
                           "host failed to drain", 8)
                if mixed:
                    pending, approval, inference, release = mixed
                    require(not (session.project / "sp-finish").exists(), "tool already settled")
                    require(not (pending.project / "sp-start").exists(), "tool bypassed approval")
                    if keep_pending:
                        proof = db.execute("SELECT phase FROM inputs WHERE session=?", (pending.sid,)).fetchone()
                        require(proof == ("approval",), "not at an approval checkpoint " + repr(proof))
                    else:
                        host.request("/api/v2/permission/" + approval["id"] + "/reply" + pending.query,
                                     {"reply": "once"}, expect=(200, 204))
                    release.set()
                deadline = time.monotonic() + 25
                while time.monotonic() < deadline and helper.poll() is None:
                    row = db.execute("""
                        SELECT i.phase,e.state FROM inputs i
                        JOIN evidence e USING(session,submission,attempt,run)
                        JOIN handoff_decision h ON h.boot=i.boot AND h.committed=1
                        WHERE i.session=? AND i.attempt=1
                    """, (session.sid,)).fetchall()
                    if row:
                        require(row == [("suspended", "completed")], "unsafe commit " + repr(row))
                        if mixed:
                            states = dict(db.execute(
                                "SELECT session,phase FROM inputs WHERE attempt=1"))
                            require(states == {session.sid: "suspended", pending.sid: "suspended",
                                               inference.sid: "finished"},
                                    "partial handoff " + repr(states))
                        # This handle belongs to this test only. The old host
                        # exits under its own lifecycle and releases the lock.
                        helper.terminate()
                        helper.wait(timeout=10)
                        break
                    time.sleep(0.01)
                else:
                    state = db.execute("SELECT phase,attempt FROM inputs WHERE session=?",
                                       (session.sid,)).fetchall()
                    raise AssertionError("no durable transfer before helper exit " + repr(state))
            finally:
                if helper.poll() is None:
                    helper.terminate()
                    helper.wait(timeout=10)
    child.wait(timeout=45)
    require(child.returncode == 0, "the old host failed shutdown")


def crash_before_dispatch(session, child, model):
    # Fault injection is limited to this run's temporary database. If SQLite
    # cannot retire the checkpoint, the provider must not receive the request.
    database = session.host.root / "host" / "execution-recovery.db"
    require(database.is_file() and not database.is_symlink(), "missing private journal")
    with contextlib.closing(sqlite3.connect(database.as_uri() + "?mode=rw", uri=True,
                                            isolation_level=None)) as db:
        db.execute("""
            CREATE TRIGGER fixture_hold_point BEFORE DELETE ON turn_points
            BEGIN SELECT RAISE(ABORT, 'simulated dispatch barrier failure'); END
        """)
        session.submit("input-checkpoint")

        def saved():
            return db.execute("""
                SELECT 1 FROM inputs i JOIN turn_points p USING(session,submission,attempt,run)
                WHERE i.session=? AND i.phase='waiting' AND i.attempt=1
            """, (session.sid,)).fetchone()

        eventually(saved, "missing first-turn checkpoint", 12)
        require(not model.seen, "a blocked dispatch reached the model")
        child.kill()
        child.wait(timeout=12)
        db.execute("DROP TRIGGER fixture_hold_point")


def change_checkpoint_metadata(session):
    root = (session.host.root / "host").resolve()
    files = list(root.rglob(f"{session.sid}.v2.jsonl"))
    require(len(files) == 1 and not files[0].is_symlink() and files[0].resolve().is_relative_to(root),
            "missing private transcript")
    lines = files[0].read_text(encoding="utf-8").splitlines()
    users = [i for i, line in enumerate(lines) if json.loads(line).get("type") == "user"]
    require(len(users) == 1, "expected one fixture submission")
    index = users[0]
    row = json.loads(lines[index])
    row["extensionCheckpoint"] = {"version": 2}
    lines[index] = json.dumps(row, ensure_ascii=False)
    files[0].write_text("\n".join(lines) + "\n", encoding="utf-8")


def lose_tool_ack(session, child, model, mode):
    missing_result = mode == "unknown"
    database = session.host.root / "host" / "execution-recovery.db"
    require(database.is_file() and not database.is_symlink(), "missing private journal")
    with contextlib.closing(sqlite3.connect(database.as_uri() + "?mode=rw", uri=True,
                                            isolation_level=None)) as db:
        if not missing_result:
            db.execute("""
                CREATE TRIGGER fixture_drop_ack BEFORE UPDATE OF state ON evidence
                WHEN NEW.state='completed'
                BEGIN SELECT RAISE(ABORT, 'simulated lost acknowledgement'); END
            """)
        start_tool(session, model)
        if not missing_result:
            eventually((session.project / "sp-finish").exists, "tool effect missing", 15)
            eventually(lambda: not session.target(), "unacknowledged call did not settle")
        row = db.execute("""
            SELECT e.state FROM evidence e JOIN inputs i USING(session,submission,attempt,run)
            WHERE i.session=? AND i.attempt=1
        """, (session.sid,)).fetchall()
        require(row == [("started",)], "expected one original unsettled call")
        child.kill()
        child.wait(timeout=12)
        if not missing_result:
            db.execute("DROP TRIGGER fixture_drop_ack")
            if mode == "conflict":
                # Model a stale successful receipt from the previous attempt.
                # Keep the journal internally consistent while leaving the original
                # tool message and its correlation tag unchanged on disk.
                db.execute("BEGIN IMMEDIATE")
                for table in ("inputs", "evidence"):
                    count = db.execute(f"UPDATE {table} SET attempt=2 WHERE session=? AND attempt=1",
                                       (session.sid,)).rowcount
                    require(count == 1, "expected one isolated attempt")
                db.execute("COMMIT")


def check_tool_ack(session, model, mode):
    recovery = session.host.request("/api/v1/host/status")["execution_recovery"]
    require(recovery["needs_review"] == 1 and recovery["unresolved_tools"] == int(mode != "lost-ack"),
            "incorrect review state after recovery " + repr(recovery))
    require(model.seen == ["input-tool"], "recovery made a model call without a checkpoint")
    require(session.history().count("input-tool") == 1, "missing or duplicated tool input")
    marker = session.project / "sp-finish"
    require((session.project / "sp-start").read_text().splitlines() == ["begin"],
            "started an ambiguous external operation more than once")
    if mode != "unknown":
        require(marker.read_text().splitlines() == ["done"], "tool effect missing or repeated")
    elif marker.exists():
        require(marker.read_text().splitlines() == ["done"], "ambiguous task was repeated")
    database = session.host.root / "host" / "execution-recovery.db"
    expected = {"unknown": "started", "conflict": "unknown", "lost-ack": "completed"}
    with contextlib.closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)) as db:
        rows = db.execute("SELECT state FROM evidence WHERE session=?", (session.sid,)).fetchall()
        require(rows == [(expected[mode],)], "wrong receipt disposition " + repr(rows))
    host = session.host
    peer = Session(host, session.project, "peer after tool interruption")
    if mode == "lost-ack":
        require(recovery["paused"] == 1 and recovery["quarantined_workspaces"] == 0,
                "a confirmed receipt should only leave a paused input")
        model.finish.set()
        peer.submit("input-confirmed")
        eventually(lambda: "reply-input-confirmed" in peer.history(), "confirmed receipt blocked peer")
    else:
        require(recovery["paused"] == 0 and recovery["quarantined_workspaces"] == 1,
                "unresolved write not isolated")
        for target in (session, peer):
            problem = host.request(target.prompt, target.body("input-blocked"), expect=(409,))
            require(problem["code"] == "workspace_quarantined" and "quarantine status" in problem["detail"],
                    "quarantine not actionable")
        require(model.seen == ["input-tool"], "blocked input reached model")
        other = session.project.parent / "unrelated"
        other.mkdir()
        control = Session(host, other, "different workspace")
        model.finish.set()
        control.submit("input-independent")
        eventually(lambda: "reply-input-independent" in control.history(), "isolation affected other workspace")
    print(f"PASS SP-18 {mode}, receipt state {expected[mode]}, one tool start, no redispatch")


def exercise(exe, root, model, upgraded, mode):
    before_dispatch = mode in ("before-dispatch", "changed-transcript")
    project = root / "project"
    project.mkdir()
    model.tool_delay = 5
    model.streaming = mode in REISSUE_CHOICES
    mixed_case = model.streaming or mode == "mixed-commit"
    replacement = None
    try:
        with fixture(exe, root, model) as (host, child):
            (root / "host" / "host.json").write_text(json.dumps({"host": {"drain_seconds": 30}}))
            before = host.connect()
            session = Session(host, project, "execution boundary")
            if mode == "revocation":
                revoke_while_pending(session, model)
                return
            if mode == "mixed":
                withdraw_mixed(session, model, before)
                return
            if mixed_case:
                mixed = start_mixed(session, model)
                committed_handoff(session, child, mixed, keep_pending=model.streaming)
                require(model.calls.empty(), "old owner began a further dispatch")
            elif before_dispatch:
                prompt = "input-checkpoint"
                crash_before_dispatch(session, child, model)
                if mode == "changed-transcript":
                    change_checkpoint_metadata(session)
            elif mode in ("lost-ack", "unknown", "conflict"):
                lose_tool_ack(session, child, model, mode)
            else:
                prompt = "input-tool"
                start_tool(session, model)
                committed_handoff(session, child)
                require(model.seen == [prompt], "old owner resubmitted after the tool")
                require((project / "sp-finish").read_text().splitlines() == ["done"],
                        "expected exactly one tool effect at commit")
            replacement = subprocess.Popen([upgraded, *child.args[1:]], cwd=root, env=host.env,
                                           stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                           stderr=subprocess.DEVNULL)

            def ready():
                require(replacement.poll() is None, "replacement failed during startup")
                boot = json.loads(host.command("status")).get("boot_id")
                return boot and boot != before["instance_id"]

            eventually(ready, "replacement was not published", 45)
            after = host.connect()
            require(after["address"] == before["address"], "handoff changed endpoint")
            host.token = after["token"]
            if mixed_case:
                choice = REISSUE_CHOICES.get(mode, "once")
                if model.streaming:
                    settle_reissued(mixed[0], mixed[1], choice)
                finish_mixed(session, model, mixed[0], mixed[2], choice)
                return
            if mode in ("lost-ack", "unknown", "conflict"):
                check_tool_ack(session, model, mode)
                return
            if mode == "changed-transcript":
                eventually(lambda: host.request("/api/v1/host/status")["execution_recovery"]["paused"] == 1,
                           "a changed transcript cannot be resumed")
                require(session.history().count(prompt) == 1 and not model.seen, "stale input replayed")
                peer = Session(host, project, "peer")
                model.finish.set()
                peer.submit("input-peer")
                eventually(lambda: "reply-input-peer" in peer.history(), "paused input blocked its peer")
                require(model.seen == ["input-peer"], "stale checkpoint reached model")
                print("PASS changed business metadata, no replay, peer completed")
                return
            marker, release = model.take()
            require(marker == prompt, "continuation lost its user message")
            release.set()
            answer = "reply-" + prompt
            eventually(lambda: answer in session.history(), "replacement did not finish")
            history = session.history()
            require(history.count(prompt) == history.count(answer) == 1, "repeated input or response")
            require(model.seen == [prompt] * (1 if before_dispatch else 2), "wrong number of model calls")
            if before_dispatch:
                print("PASS SP-16/24 crash before first dispatch, one user message and one model call")
                return
            require((project / "sp-finish").read_text().splitlines() == ["done"],
                    "tool was dispatched twice")
            print("PASS SP-16/18 committed handoff, launcher loss, one tool write and two model calls")
    finally:
        if replacement is not None:
            try:
                replacement.wait(timeout=20)
            except subprocess.TimeoutExpired:
                replacement.terminate()
                replacement.wait(timeout=10)
                raise


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--upgraded", type=Path)
    modes = parser.add_mutually_exclusive_group()
    for case in ("before-dispatch", "changed-transcript", "lost-ack", "unknown", "conflict", "mixed", "mixed-commit",
                 *REISSUE_CHOICES, "revocation"):
        modes.add_argument("--" + case, dest="mode", action="store_const", const=case)
    parser.add_argument("--scratch", type=Path, required=True)
    args = parser.parse_args()
    with temporary_project(args.scratch) as root, Model() as model:
        exercise(args.exe.resolve(), root, model, (args.upgraded or args.exe).resolve(),
                 args.mode)


if __name__ == "__main__":
    main()
