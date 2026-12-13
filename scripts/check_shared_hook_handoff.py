"""SP-16. A completed external hook pins an unanswered tool Ask to its current owner."""

import argparse
import contextlib
import json
import sqlite3
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from check_shared_execution import Model, SHELL_TOOL, Session, eventually, fixture, require
from check_shared_turn_handoff import request_tool


def install_hook(project):
    settings = project / ".cac"
    settings.mkdir()
    marker = project / "pre-hook.ndjson"
    # The child records only the event and the call it received. The permission
    # decision still goes through the host's real interactive approval service.
    child = """
import json, sys
payload = json.load(sys.stdin)
record = [payload["hook_event_name"], payload["tool_name"], payload["tool_use_id"]]
with open(sys.argv[1], "a", encoding="utf-8") as f:
    f.write(json.dumps(record) + "\\n")
print(json.dumps({"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"ask"}}))
"""
    hook = {"type": "command", "command": sys.executable,
            "args": ["-I", "-B", "-c", child, str(marker)]}
    document = {"hooks": {"PreToolUse": [{"matcher": SHELL_TOOL, "hooks": [hook]}]}}
    (settings / "settings.json").write_text(json.dumps(document), encoding="utf-8")
    return marker


def exercise(exe, root, model, legacy):
    project = root / "project"
    project.mkdir()
    marker = install_hook(project)
    model.tool_delay = 1
    with fixture(exe, root, model) as (host, child):
        boot = host.connect()["instance_id"]
        session = Session(host, project, "external hook before pending approval")
        row = request_tool(session, model)
        require(marker.is_file(), "external PreToolUse did not run")

        def single_hook():
            rows = [json.loads(line) for line in marker.read_text(encoding="utf-8").splitlines()]
            require(rows == [["PreToolUse", SHELL_TOOL, "tool-fixture-1"]], "pre-hook missing or duplicated")

        single_hook()
        print("PASS external PreToolUse ran once before the pending tool approval", flush=True)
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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--scratch", type=Path, required=True)
    parser.add_argument("--legacy", action="store_true", help="Control with a build predating approval_points")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(dir=args.scratch.resolve(), prefix="sp16-hook-") as root, Model() as model:
        exercise(args.exe.resolve(), Path(root), model, args.legacy)


if __name__ == "__main__":
    main()
