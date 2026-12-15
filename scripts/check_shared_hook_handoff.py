"""SP-16. A completed external hook pins an unanswered tool Ask to its current owner."""

import argparse
import contextlib
import json
import sqlite3
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from check_shared_execution import Model, SHELL_TOOL, Session, eventually, fixture, require
from check_shared_turn_handoff import (
    committed_handoff, finish_mixed, request_tool, settle_reissued, start_mixed,
)


def install_hook(project, event, matcher=SHELL_TOOL):
    settings = project / ".cac"
    settings.mkdir(exist_ok=True)
    marker = project / "pre-hook.ndjson"
    # The child records only the event and the call it received. The permission
    # decision still goes through the host's real interactive approval service.
    child = """
import json, sys
payload = json.load(sys.stdin)
record = [payload["hook_event_name"], payload["tool_name"], payload["tool_use_id"]]
with open(sys.argv[1], "a", encoding="utf-8") as f:
    f.write(json.dumps(record) + "\\n")
print(json.dumps({"hookSpecificOutput":{"hookEventName":payload["hook_event_name"],"permissionDecision":"ask"}}))
"""
    hook = {"type": "command", "command": sys.executable,
            "args": ["-I", "-B", "-c", child, str(marker)]}
    document = {"hooks": {event: [{"matcher": matcher, "hooks": [hook]}]}}
    (settings / "settings.json").write_text(json.dumps(document), encoding="utf-8")
    return marker


def exercise(exe, root, model, legacy, event):
    project = root / "project"
    project.mkdir()
    marker = install_hook(project, event)
    model.tool_delay = 1
    with fixture(exe, root, model) as (host, child):
        boot = host.connect()["instance_id"]
        session = Session(host, project, "external hook before pending approval")
        row = request_tool(session, model)
        require(marker.is_file(), f"external {event} did not run")

        def single_hook():
            rows = [json.loads(line) for line in marker.read_text(encoding="utf-8").splitlines()]
            require(rows == [[event, SHELL_TOOL, "tool-fixture-1"]], "pre-hook missing or duplicated")

        single_hook()
        print(f"PASS external {event} ran once before the pending tool approval", flush=True)
        journal = root / "host" / "execution-recovery.db"
        with contextlib.closing(sqlite3.connect(journal.as_uri() + "?mode=ro", uri=True)) as db:
            def pinned():
                if not legacy:
                    require(not db.execute("SELECT 1 FROM approval_points WHERE session=?",
                                           (session.sid,)).fetchone(), "external hook marked transferable")
                require(db.execute("SELECT attempt FROM inputs WHERE session=?",
                                   (session.sid,)).fetchall() == [(1,)], "tool received another attempt")
                require(not (project / "sp-start").exists(), "tool started without an approval")

            pinned()
            with ThreadPoolExecutor(max_workers=1) as pool:
                switch = pool.submit(host.command, "host", "restart", ok=False)
                eventually(lambda: host.request("/api/v1/host/status").get("phase") == "Draining",
                           "restart never drained", 8)
                pinned()
                switch.result(timeout=16)
            eventually(lambda: host.request("/api/v1/host/status").get("phase") == "Serving",
                       "old owner was not restored")
            pinned()
        require(child.poll() is None and host.connect()["instance_id"] == boot, "old owner changed")
        current = host.request("/api/v2/permission" + session.query)
        require([item["id"] for item in current if item.get("sessionID") == session.sid] == [row["id"]],
                "pending approval identity lost")
        single_hook()
        print("PASS restart withdrew before transfer and preserved the sole pending approval", flush=True)
        host.request("/api/v2/permission/" + row["id"] + "/reply" + session.query,
                     {"reply": "once"}, expect=(200, 204))
        text, release = model.take()
        require(text == "input-tool", "missing model continuation")
        release.set()
        eventually(lambda: "reply-input-tool" in session.history(), "tool did not finish")
        single_hook()
        for filename, content in (("sp-start", "begin"), ("sp-finish", "done")):
            require((project / filename).read_text().splitlines() == [content], "duplicate or lost tool effect")
        require(model.seen == ["input-tool", "input-tool"], "model request replayed")
        print("PASS original approval executed exactly one tool and neither model nor hook reran", flush=True)


def changed_hook(exe, root, model, event, unmatched):
    """A command installed between the two owners must never run on an old request."""
    project = root / "project"
    project.mkdir()
    model.tool_delay = 5

    def reap(process):
        try:
            process.wait(timeout=20)
        except subprocess.TimeoutExpired:
            process.terminate()
            process.wait(timeout=10)
            raise

    with contextlib.ExitStack() as processes, fixture(exe, root, model) as (host, child):
        (root / "host" / "host.json").write_text(json.dumps({"host": {"drain_seconds": 30}}))
        boot = host.connect()["instance_id"]
        session = Session(host, project, "unrelated tool")
        mixed = start_mixed(session, model)
        pending, row, inference, _ = mixed
        committed_handoff(session, child, mixed, keep_pending=True)
        marker = install_hook(pending.project, event, "Edit" if unmatched else SHELL_TOOL)
        replacement = subprocess.Popen(child.args, cwd=root, env=host.env, stdin=subprocess.DEVNULL,
                                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        processes.callback(reap, replacement)

        def published():
            require(replacement.poll() is None, "replacement failed during startup")
            current = json.loads(host.command("status")).get("boot_id")
            return current and current != boot

        eventually(published, "replacement was not published", 45)
        host.token = host.connect()["token"]
        if unmatched:
            settle_reissued(pending, row, "once")
            finish_mixed(session, model, pending, inference, "once")
            require(not marker.exists(), f"unmatched {event} command was started")
            print(f"PASS unrelated {event} matcher preserved the pending approval transfer")
            return
        database = root / "host" / "execution-recovery.db"
        with contextlib.closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)) as db:
            def blocked():
                return db.execute("SELECT phase,attempt FROM inputs WHERE session=?",
                                  (pending.sid,)).fetchall() == [("needs_review", 2)]

            eventually(blocked, "changed hook did not stop restored authorization", 18)
        host.request("/api/v2/permission/" + row["id"] + "/reply" + pending.query,
                     {"reply": "once"}, expect=(400, 404, 409, 410))
        require(not any(r.get("sessionID") == pending.sid for r in
                        host.request("/api/v2/permission" + pending.query)), "unexpected reissued approval")
        prompt, release = model.take()
        require(prompt == "input-tool", "unrelated tool did not resume")
        release.set()
        eventually(lambda: "reply-input-tool" in session.history(), "unrelated tool lost")
        require("reply-input-busy" in inference.history(), "unrelated model did not finish")
        require(model.seen == ["input-tool", "input-tool", "input-busy", "input-tool"], "model replay")
        require(not marker.exists(), f"{event} ran before the user could review new settings")
        require(not any((pending.project / name).exists() for name in ("sp-start", "sp-finish")),
                "tool ran despite changed settings")
        print(f"PASS new {event} blocked old authorization, no hook/tool replay, other two sessions finished")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--scratch", type=Path, required=True)
    parser.add_argument("--hook", choices=("PreToolUse", "PermissionRequest"), default="PreToolUse")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--unmatched", action="store_true", help="Install an unrelated Edit hook after transfer")
    mode.add_argument("--after-transfer", action="store_true", help="Install a new hook after the old owner exits")
    mode.add_argument("--legacy", action="store_true", help="Control with a build predating approval_points")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(dir=args.scratch.resolve(), prefix="sp16-hook-") as root, Model() as model:
        if args.after_transfer or args.unmatched:
            changed_hook(args.exe.resolve(), Path(root), model, args.hook, args.unmatched)
        else:
            exercise(args.exe.resolve(), Path(root), model, args.legacy, args.hook)


if __name__ == "__main__":
    main()
