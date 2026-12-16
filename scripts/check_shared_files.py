"""SP-06/30. Two real kernels perform relative file operations in one scratch checkout."""
import argparse
import contextlib
import json
import sqlite3
import subprocess
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from queue import Empty, Queue

from check_shared_execution import Session, eventually, fixture, require


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        messages = request["messages"]
        text = str(messages)
        owners = [name for name in ("shared", "private", "editor", "worktree") if "input-files-" + name in text]
        message = {"role": "assistant", "content": "auxiliary"}
        if owners and not any(s in text for s in (
                "You will generate a short title", "You predict what the user will type next")):
            answer = Queue()
            self.server.calls.put((owners, request, answer))
            while not self.server.finish.is_set():
                try:
                    message = answer.get(timeout=0.3)
                    break
                except Empty:
                    continue
        data = json.dumps({
            "choices": [{"message": message, "finish_reason": "tool_calls" if "tool_calls" in message else "stop"}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
        }).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        with contextlib.suppress(ConnectionError):
            self.end_headers()
            self.wfile.write(data)


class FileModel(ThreadingHTTPServer):
    streaming = False
    tool_delay = None

    def __init__(self):
        super().__init__(("127.0.0.1", 0), Handler)
        self.calls = Queue()
        self.finish = threading.Event()
        self.sequence = 0
        self.thread = threading.Thread(target=self.serve_forever, daemon=True)
        self.thread.start()

    def __exit__(self, *args):
        self.finish.set()
        self.shutdown()
        self.thread.join()
        super().__exit__(*args)

    def next(self, owner, session=None, previous=None):
        deadline = time.monotonic() + 60
        while time.monotonic() < deadline:
            try:
                owners, request, answer = self.calls.get(timeout=0.35)
            except Empty:
                if session is not None:
                    # Real permission endpoint. Only authorize this isolated session, once.
                    rows = session.host.request("/api/v2/permission" + session.query)
                    for row in rows:
                        if row.get("sessionID") == session.sid:
                            session.host.request("/api/v2/permission/" + row["id"] + "/reply" + session.query,
                                                 {"reply": "once"})
                continue
            require(owners == [owner], "model conversation crossed execution owners")
            output = ""
            if previous:
                replies = [m for m in request["messages"]
                           if m["role"] == "tool" and m.get("tool_call_id") == previous]
                require(len(replies) == 1, "missing or repeated tool result " + previous)
                output = str(replies[0]["content"])
            return request, answer, output
        raise AssertionError("no model continuation after " + (previous or owner))

    def tool(self, turn, name, **arguments):
        request, answer, _ = turn
        require(any(t.get("function", {}).get("name") == name for t in request.get("tools", [])),
                "missing tool schema " + name)
        self.sequence += 1
        call_id = f"fixture-{name}-{self.sequence}"
        answer.put({"role": "assistant", "content": None, "tool_calls": [{
            "id": call_id, "type": "function",
            "function": {"name": name, "arguments": json.dumps(arguments)},
        }]})
        return call_id


def checkout(project):
    def git(*args):
        subprocess.run(["git", "-c", f"core.hooksPath={project / 'no-hooks'}",
                        "-c", "user.name=File test", "-c", "user.email=test@example.invalid",
                        "-c", "commit.gpgSign=false", *args],
                       cwd=project, stderr=subprocess.PIPE, stdout=subprocess.PIPE, check=True)
    git("init", "-q")
    (project / "state.txt").write_text("original-v1")
    git("add", "state.txt")
    git("commit", "-m", "fixture")
    git("worktree", "add", "--detach", str(project.parent / "sibling"), "HEAD")
    (project / "untouched.txt").write_text("original-dirty")
    (project.parent / "sibling" / "untouched.txt").write_text("sibling-dirty")


def assert_private_records(host):
    def dump(directory):
        db = directory / "session_meta.db"
        with contextlib.closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True)) as conn:
            require(conn.execute("pragma quick_check").fetchone()[0] == "ok", "invalid session database")
            sql = "\n".join(conn.iterdump())
        transcripts = directory / ".cac" / "projects"
        return sql, "\n".join(file.read_text(encoding="utf-8") for file in transcripts.rglob("*.jsonl"))

    base = host.root / "host"
    private, = (base / "runs").glob("headless-*")
    information = json.loads((private / "private-run-v1.json").read_text())
    require(information["reclaim_candidate"] and information["delivered_at"], "private delivery not recorded")
    shared_sql, shared = dump(base)
    private_sql, records = dump(private)
    require("input-files-shared" in shared and "input-files-private" in records,
            "missing private or shared transcript")
    require("input-files-private" not in shared_sql + shared and "input-files-shared" not in private_sql + records,
            "shared and private storage crossed")
    print("PASS both session databases, transcript separation and private delivery", flush=True)


def exercise(host, project, model, absolute, private_edit):
    # Deliberately use the same relative path at the host's startup location and in the project.
    target = project / "state.txt"
    decoy = host.root / target.name
    protected = project / "restricted.txt"
    protected.write_text("restricted-content")
    # The standalone process has no interactive approver. Grant a single exact read.
    settings = project / ".cac"
    settings.mkdir(exist_ok=True)
    (settings / "settings.local.json").write_text(json.dumps({"permissions": {
        "allow": [f"Read({target})"], "deny": [f"Edit({protected})"],
    }}))
    decoy.write_text("unrelated-host-file")
    relative = target.name
    file_path = str(target) if absolute else relative
    new_path = str(project / "shared-only.txt") if absolute else "shared-only.txt"
    concurrent = "original-v1\nconcurrent-v2"
    baseline = host.connect()["instance_id"]
    shared = Session(host, project, "shared file owner")
    body = shared.body("input-files-shared")
    body["allowed_tools"] = ["Read", "Edit", "Write"]
    host.request(shared.prompt, body, expect=(202,))

    def step(turn, name, **arguments):
        call = model.tool(turn, name, **arguments)
        return model.next("shared", shared, call)

    held = step(model.next("shared"), "Read", file_path=file_path)
    require("original-v1" in held[2], "shared Read resolved outside project: " + held[2][:160])
    print("PASS shared Read now held at the model with project revision 1", flush=True)
    sibling = Session(host, project.parent / "sibling", "other physical checkout")
    sibling_body = sibling.body("input-files-worktree")
    sibling_body["allowed_tools"] = ["Read", "Edit"]
    host.request(sibling.prompt, sibling_body, expect=(202,))
    first_call = model.tool(model.next("worktree"), "Read", file_path=relative)
    other = model.next("worktree", sibling, first_call)
    require("original-v1" in other[2], "sibling read did not resolve to its own worktree")
    private = subprocess.Popen([
        host.exe, "-p", "input-files-private", "--model-address", f"127.0.0.1:{model.server_port}",
        "--model", "codeagent.provider.loopback-text/fixture",
        "--allowed-tools", "Read,Edit,Write" if private_edit else "Read",
        *(["--permission-mode", "acceptEdits"] if private_edit else []),
    ], cwd=project, env=host.env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    try:
        blocked = model.tool(model.next("private"), "Read", file_path=protected.name)
        denied = model.next("private", previous=blocked)
        require("restricted-content" not in denied[2] and any(word in denied[2].lower()
                for word in ("approval", "rejected", "denied", "refused", "permission")),
                "first tool reached a private file without an approval: " + denied[2][:180])
        print("PASS unapproved first private Read refused, no indefinite wait", flush=True)
        read = model.tool(denied, "Read", file_path=file_path)
        turn = model.next("private", previous=read)
        require("original-v1" in turn[2], "private Read did not see revision 1: " + turn[2][:160])
        print("PASS simultaneous independent -p Read of project revision 1", flush=True)
        if private_edit:
            blocked = model.tool(turn, "Edit", file_path=protected.name,
                                 old_string="restricted-content", new_string="unwanted")
            turn = model.next("private", previous=blocked)
            require(protected.read_text() == "restricted-content", "explicit deny lost to acceptEdits")
            write = model.tool(turn, "Write", file_path="private-only.txt", content="private-created")
            turn = model.next("private", previous=write)
            require((project / "private-only.txt").is_file(), "private Write failed: " + turn[2][:180])
            require((project / "private-only.txt").read_text() == "private-created", "private Write missed project")
            edited = model.tool(turn, "Edit", file_path=file_path, old_string="original-v1", new_string=concurrent)
            turn = model.next("private", previous=edited)
            require(target.read_text() == concurrent, "private edit failed: " + turn[2][:160])
        else:
            editor = Session(host, project, "second shared editor")
            body = editor.body("input-files-editor")
            body["allowed_tools"] = ["Read", "Edit"]
            host.request(editor.prompt, body, expect=(202,))
            read = model.tool(model.next("editor"), "Read", file_path=file_path)
            ready = model.next("editor", editor, read)
            require("original-v1" in ready[2], "second shared owner read the wrong project")
            print("PASS second shared editor read revision 1", flush=True)
            edit = model.tool(ready, "Edit", file_path=file_path, old_string="original-v1", new_string=concurrent)
            done = model.next("editor", editor, edit)
            require(target.read_text() == concurrent, "second shared edit failed: " + done[2][:160])
            done[1].put({"role": "assistant", "content": "editor-finished"})
            eventually(lambda: "editor-finished" in editor.history(), "second shared owner did not finish")
        require(held[1].empty() and host.connect()["instance_id"] == baseline, "shared owner interrupted")
        print("PASS real concurrent -p Read, concurrent Edit published project revision 2", flush=True)
        sibling_edit = model.tool(other, "Edit", file_path=relative,
                                  old_string="original-v1", new_string="sibling-v2")
        sibling_result = model.next("worktree", sibling, sibling_edit)
        require((sibling.project / "state.txt").read_text() == "sibling-v2", "linked worktree edit was lost")
        sibling_result[1].put({"role": "assistant", "content": "sibling-finished"})
        eventually(lambda: "sibling-finished" in sibling.history(), "sibling did not finish")
        require((project / "untouched.txt").read_text() == "original-dirty"
                and (sibling.project / "untouched.txt").read_text() == "sibling-dirty",
                "unrelated dirty worktree files changed")
        print("PASS concurrent linked checkout used independent file and preserved dirty files", flush=True)
        refused = step(held, "Edit", file_path=file_path, old_string="original-v1", new_string="stale-overwrite")
        require("re-read" in refused[2],
                "stale edit did not report a conflict: " + refused[2][:160])
        require(target.read_text() == concurrent, "stale edit silently overwrote another owner")
        blocked_write = step(refused, "Write", file_path="./" + relative, content="stale-write", overwrite=True)
        require("re-read" in blocked_write[2] and target.read_text() == concurrent,
                "stale overwrite silently ignored a path alias: " + blocked_write[2][:180])
        fresh = step(blocked_write, "Read", file_path=file_path)
        require("concurrent-v2" in fresh[2], "shared re-read returned stale content")
        edited = step(fresh, "Edit", file_path=file_path, old_string="original-v1", new_string="reviewed-v3")
        require(target.read_text() == "reviewed-v3\nconcurrent-v2", "fresh edit failed: " + edited[2][:160])
        written = step(edited, "Write", file_path=new_path, content="created")
        require((project / "shared-only.txt").read_text() == "created", "relative Write missed the checkout")
        require(decoy.read_text() == "unrelated-host-file" and not (host.root / "shared-only.txt").exists(),
                "a tool modified the host launch directory")
        written[1].put({"role": "assistant", "content": "shared-finished"})
        eventually(lambda: "shared-finished" in shared.history(), "shared completion not visible")
        print("PASS stale Edit and Write refused despite unchanged match, explicit re-read and corrected Edit, host untouched", flush=True)
        read = model.tool(turn, "Read", file_path=file_path)
        done = model.next("private", previous=read)
        require("reviewed-v3" in done[2], "private re-read did not see the shared edit: " + done[2][:160])
        done[1].put({"role": "assistant", "content": "private-finished"})
        data, _ = private.communicate(timeout=60)
        require(private.returncode == 0 and b"private-finished" in data, "private process did not finish")
        require(host.connect()["instance_id"] == baseline, "shared owner changed after private exit")
        print("PASS standalone -p re-read of revised file, independent process exit", flush=True)
        assert_private_records(host)
    finally:
        if private.poll() is None:
            private.kill()
            private.wait(timeout=10)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exe", type=Path)
    parser.add_argument("--scratch", type=Path, required=True)
    parser.add_argument("--absolute-control", action="store_true",
                        help="Control experiment with explicit paths to separate routing from conflict handling")
    parser.add_argument("--private-edit", action="store_true",
                        help="Use headless acceptEdits for the concurrent writer instead of a second shared session")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(dir=args.scratch.resolve(), prefix="shared-files-") as directory:
        root = Path(directory)
        project = root / "project"
        project.mkdir()
        checkout(project)
        with FileModel() as model, fixture(args.exe.resolve(), root, model) as (host, _):
            print("Starting", "absolute path control" if args.absolute_control else "relative paths", flush=True)
            exercise(host, project, model, args.absolute_control, args.private_edit)


if __name__ == "__main__":
    main()
