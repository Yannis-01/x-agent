"""Exercise the packaged shared host through independent loopback HTTP connections.

Each run owns a new directory and a deterministic local model. The model blocks
until the test releases it, so an HTTP receipt cannot be mistaken for execution.
"""
import argparse
import contextlib
import http.client
import json
import os
import shutil
import subprocess
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from queue import Queue
from urllib.parse import urlencode

from check_shared_host_scenarios import Host, Subscription, require

SHELL_TOOL = "PowerShell" if os.name == "nt" else "Bash"
MODEL = {"providerID": "codeagent.provider.loopback-text", "modelID": "fixture"}


def eventually(probe, label, timeout=25):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        result = probe()
        if result:
            return result
        time.sleep(0.06)
    raise AssertionError(label)


@contextlib.contextmanager
def temporary_project(parent):
    parent = parent.resolve()
    if os.name != "nt":
        with tempfile.TemporaryDirectory(dir=parent) as directory:
            yield Path(directory)
        return

    # Windows provisions a persistent launch key per data path. Reuse only
    # the slot name. Never open or clean an existing directory.
    index = 0
    while True:
        root = parent / f"host-test-{index}"
        try:
            root.mkdir(mode=0o700)
            break
        except FileExistsError:
            index += 1
    identity = root.lstat()
    try:
        yield root
    finally:
        # Private -p logs can exceed MAX_PATH. stop may acknowledge before
        # the replacement process has released its SQLite handles.
        prefix = "\\\\?\\"
        storage = str(root)
        if not storage.startswith(prefix):
            storage = prefix + ("UNC\\" + storage[2:] if storage.startswith("\\\\") else storage)
        deadline = time.monotonic() + 10
        while True:
            if not os.path.samestat(identity, root.lstat()) or root.resolve() != root:
                raise RuntimeError("temporary project changed ownership")
            try:
                shutil.rmtree(storage)
                break
            except OSError as exc:
                if getattr(exc, "winerror", None) not in (32, 145) or time.monotonic() >= deadline:
                    raise
                time.sleep(0.1)


class Model(ThreadingHTTPServer):
    def __init__(self):
        super().__init__(("127.0.0.1", 0), Handler)
        self.calls = Queue()
        self.finish = threading.Event()
        self.streaming = False
        self.tool_delay = None
        self.seen = []
        self.background = threading.Thread(target=self.serve_forever, daemon=True)
        self.background.start()

    def take(self):
        return self.calls.get(timeout=20)

    def __exit__(self, *args):
        self.finish.set()
        self.shutdown()
        self.background.join()
        super().__exit__(*args)


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def stream(self, markers):
        def delta(text):
            return "data: " + json.dumps({"choices": [{"index": 0, "delta": {"content": text},
                "finish_reason": None}]}, ensure_ascii=False) + "\n\n"
        real = markers and markers[-1] == "input-stream"
        parts = [delta("草稿🌱" + "跨端进度" * 40)] * 8 if real else [delta("auxiliary")]
        start = "".join(parts).encode("utf8")
        end = (delta("末帧完成") + 'data: {"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}\n\n'
               'data: {"choices":[],"usage":{"prompt_tokens":1,"completion_tokens":16}}\n\n'
               'data: [DONE]\n\n').encode("utf8")
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(start) + len(end)))
        with contextlib.suppress(ConnectionError):
            self.end_headers()
            # Fragment UTF-8 deliberately, never at a fixed character boundary.
            for i in range(0, len(start), 127):
                self.wfile.write(start[i:i + 127])
            self.wfile.flush()
            if real:
                release = threading.Event()
                self.server.calls.put(("input-stream", release))
                if not release.wait(60):
                    return
            self.wfile.write(end)

    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        user = [m["content"] for m in request["messages"] if m["role"] == "user"]
        markers = [m for m in user if isinstance(m, str) and m.startswith("input-")]
        text = "auxiliary"
        if request.get("stream") and (not markers or markers[-1] != "input-tool"):
            return self.stream(markers)
        if markers and not any(s in str(request["messages"]) for s in (
            "You will generate a short title", "You predict what the user will type next",
        )):
            text = "reply-" + markers[-1]
            self.server.seen.append(markers[-1])
            release = threading.Event()
            self.server.calls.put((markers[-1], release))
            deadline = time.monotonic() + 60
            while not self.server.finish.is_set() and not release.wait(0.05):
                if time.monotonic() > deadline:
                    self.send_error(504)
                    return
        message = {"role": "assistant", "content": text}
        finish = "stop"
        if text == "reply-input-tool" and not any(m["role"] == "tool" for m in request["messages"]):
            require(any(t.get("function", {}).get("name") == SHELL_TOOL for t in request.get("tools", [])),
                    "model did not receive the shell schema")
            finish = "tool_calls"
            seconds = self.server.tool_delay
            command = (f"Add-Content -LiteralPath sp-start -Value begin; Start-Sleep -Seconds {seconds}; "
                       "Add-Content -LiteralPath sp-finish -Value done" if os.name == "nt" else
                       f"echo begin >> sp-start; sleep {seconds}; echo done >> sp-finish")
            message = {"role": "assistant", "content": None, "tool_calls": [{
                "id": "tool-fixture-1", "type": "function", "function": {"name": SHELL_TOOL,
                "arguments": json.dumps({"command": command})}}]}
        payload = json.dumps({
            "choices": [{"message": message, "finish_reason": finish}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
        }).encode()
        if request.get("stream"):
            if finish == "tool_calls":
                message["tool_calls"][0]["index"] = 0
                message.pop("content")
            frame = {"choices": [{"index": 0, "delta": message, "finish_reason": None}]}
            stop = {"choices": [{"index": 0, "delta": {}, "finish_reason": finish}],
                    "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}}
            payload = ("data: " + json.dumps(frame) + "\n\ndata: " + json.dumps(stop)
                       + "\n\ndata: [DONE]\n\n").encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream" if request.get("stream") else "application/json")
        self.send_header("Content-Length", str(len(payload)))
        # A cancelled or killed owner deliberately drops the model connection.
        with contextlib.suppress(ConnectionError):
            self.end_headers()
            self.wfile.write(payload)


@contextlib.contextmanager
def fixture(exe, root, model):
    host = Host(exe, root)
    host.env["CODEAGENT_MODEL_TOKEN"] = "local-fixture-only"
    storage = root / "host"
    storage.mkdir()
    missing = root / "missing"
    missing.mkdir()
    host.env["CODEAGENT_SIDECAR_EXTENSIONS_DIR"] = str(missing)
    # Let the product launcher provision the per-directory discovery key.
    # An idle exit preserves desired_running and the stable endpoint.
    try:
        first = host.connect()
    except BaseException:
        with contextlib.suppress(Exception):
            host.command("stop")
        raise
    policy = storage / "host.json"
    child = None
    try:
        policy.write_text('{"host":{"idle_exit_enabled":true,"idle_grace_seconds":0}}')
        eventually(lambda: not json.loads(host.command("status"))["running"], "idle cleanup")
        policy.write_text(json.dumps({"host": {"drain_seconds": 60 if model.tool_delay == 68 else 2},
            "required_workspace_extensions": {str(missing): ["not-installed"]}}))
        child = subprocess.Popen([
            exe, "resident-run", "--disable-update", "--bind", "127.0.0.1:0",
            "--data-dir", str(storage), "--model-address", f"127.0.0.1:{model.server_port}",
            "--model", "fixture", *(["--model-streaming", "true"] if model.streaming else []),
        ], cwd=root, env=host.env, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

        def ready():
            require(child.poll() is None, "model host failed during startup")
            status = json.loads(host.command("status"))
            return status.get("boot_id") and status["boot_id"] != first["instance_id"]

        eventually(ready, "model host not published", 45)
        client = host.connect()
        host.address = client["address"]
        host.token = client["token"]
        require(host.address == first["address"], "endpoint drift")
        yield host, child
    finally:
        model.finish.set()
        try:
            host.command("stop")
        finally:
            if child and child.poll() is None:
                try:
                    child.wait(timeout=20)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait()
                    raise


class Session:
    def __init__(self, host, project, title):
        self.host = host
        self.project = project
        self.sid = host.session(project, title)
        self.query = "?" + urlencode({"directory": str(project)})
        self.path = "/api/v2/session/" + self.sid
        self.prompt = self.path + "/prompt_async" + self.query

    def body(self, marker):
        return {"queued": True, "model": MODEL, "allowed_tools": [], "parts": [{"type": "text", "text": marker}]}

    def submit(self, marker):
        return self.host.request(self.prompt, self.body(marker), expect=(202,))

    def history(self):
        data = self.host.request(self.path + "/message" + self.query)["data"]
        return [p["text"] for m in data for p in m["parts"] if p.get("type") == "text"]

    def target(self):
        conn = http.client.HTTPConnection(self.host.address, timeout=8)
        try:
            conn.request("GET", "/api/v2/session/status" + self.query, headers={
                "Authorization": "Bearer " + self.host.token, "X-CodeAgent-Run-Session": self.sid,
            })
            response = conn.getresponse()
            require(response.status == 200, "status unavailable")
            response.read()
            return response.getheader("x-codeagent-active-run")
        finally:
            conn.close()


def writers(session, model, count):
    head = session.submit("input-head")
    name, release = model.take()
    require(name == "input-head" and head["status"] == "started", "head did not start")
    barrier = threading.Barrier(count, timeout=12)

    def submit(index):
        text = f"input-queue-{index}"
        barrier.wait()
        receipt = session.submit(text)
        require(receipt["status"] == "queued", "concurrent second writer")
        return receipt["commandUuid"], text

    with ThreadPoolExecutor(max_workers=count) as pool:
        receipts = dict(pool.map(submit, range(count)))
    require(len(receipts) == count and model.calls.empty(), "duplicate receipt or execution")
    # No assumptions about allocation order or private identifier syntax.
    # Derive the public order from persisted message identifiers and check
    # the model saw each distinct input once, in that same order.
    expected = ["input-head", "reply-input-head"]
    release.set()
    for _ in range(count):
        marker, release = model.take()
        require(marker in receipts.values() and marker not in expected, "unexpected model input")
        require(model.calls.empty(), "overlapping model execution")
        expected.extend([marker, "reply-" + marker])
        release.set()
    eventually(lambda: session.history() == expected, "incomplete or reordered history")
    with ThreadPoolExecutor(max_workers=2) as pool:
        views = list(pool.map(lambda _: session.history(), range(2)))
    require(views == [expected, expected], "readers diverged")
    rows = session.host.request(session.path + "/message" + session.query)["data"]
    actual = [(row["info"]["id"], row["parts"][0]["text"]) for row in rows if row["info"]["role"] == "user"]
    require(dict(actual[1:]) == receipts, "receipt/history mismatch")
    print(f"PASS SP-05 independent HTTP writers={count}, receipts, serialized calls, two equal histories", flush=True)



def workspace_admission(host, project, model):
    healthy = Session(host, project, "normal")
    unavailable = Session(host, project.parent / "missing", "missing-required")
    healthy.submit("input-independent")
    name, release = model.take()
    require(name == "input-independent", "unrelated execution did not reach the model")
    host.request(unavailable.prompt, unavailable.body("input-dependency"), expect=(503,))
    status = host.request("/api/v1/host/status")
    require(status["phase"] == "Serving" and status["execution_recovery"]["unavailable_workspaces"] == 1,
            "management or workspace isolation lost")
    require(not unavailable.history(), "unavailable workspace accepted a prompt")
    release.set()
    eventually(lambda: "reply-input-independent" in healthy.history(), "failed to finish unaffected work")
    require("input-dependency" not in model.seen, "required extension was bypassed")
    print("PASS SP-14 missing required extension, healthy workspace completing, management responding", flush=True)


def concurrent_views(host, project, model):
    session = Session(host, project, "continuous updates")
    with contextlib.closing(Subscription(host, project)) as notifications:
        first = session.submit("input-one")
        name, release = model.take()
        require(name == "input-one", "initial call missing")
        notifications.read_until(session.sid)
        second = session.submit("input-two")
        require(second["status"] == "queued", "second did not queue")
        with contextlib.closing(Subscription(host, project)) as later:
            history = session.history()
            require(history == [name] and session.target() == first["prompt_id"], "late reader missed active input")
            release.set()
            name, release = model.take()
            require(name == "input-two", "second did not run")
            later.read_until(session.sid)
            snapshot = session.history()
            require(snapshot == ["input-one", "reply-input-one", "input-two"], "intermediate snapshot diverged")
            release.set()
            expected = snapshot + ["reply-input-two"]
            eventually(lambda: session.history() == expected and session.target() is None, "wrong final view")
            with contextlib.closing(Subscription(host, project, notifications.cursor)) as replay:
                replay.read_until(session.sid)
                require(session.history() == expected, "replayed events duplicated history")
    print("PASS SP-10/33 snapshot during queued writes, late join and replay converge", flush=True)


def lost_receipt(session, model):
    # The server has started the model before the client discards the response.
    conn = http.client.HTTPConnection(session.host.address, timeout=15)
    try:
        conn.request("POST", session.prompt, json.dumps(session.body("input-lost")), headers={
            "Content-Type": "application/json", "Authorization": "Bearer " + session.host.token,
        })
        marker, release = model.take()
        require(marker == "input-lost", "wrong invocation")
    finally:
        conn.close()
    release.set()
    expected = ["input-lost", "reply-input-lost"]
    eventually(lambda: session.history() == expected, "accepted input disappeared")
    require(session.history() == expected and model.seen.count(marker) == 1, "replayed POST")
    print("PASS SP-07 drop unread receipt after admission, two reads, one call", flush=True)


def drain(session, model, upgrade=None):
    host = session.host
    before = host.connect()["instance_id"]
    session.submit("input-blocked")
    name, release = model.take()
    require(name == "input-blocked", "missing blocked operation")
    with ThreadPoolExecutor(max_workers=1) as pool:
        if upgrade is None:
            pending = pool.submit(host.command, "host", "restart", ok=False)
        else:
            pending = pool.submit(upgrade.command, "resident-connect", "--data-dir",
                                  str(host.root / "host"), ok=False)
        def draining():
            status = host.request("/api/v1/host/status")
            return status.get("phase") == "Draining"
        eventually(draining, "upgrade failed to stop acceptance", 6)
        require("input-blocked" in session.history(), "read failed during drain")
        pending.result(timeout=12)
    require(host.connect()["instance_id"] == before, "deadline switched the host")
    release.set()
    eventually(lambda: "reply-input-blocked" in session.history(), "drain cancelled task")
    session.submit("input-after-timeout")
    name, release = model.take()
    require(name == "input-after-timeout", "host did not accept new work")
    release.set()
    eventually(lambda: "reply-input-after-timeout" in session.history(), "missing post-timeout write")
    print("PASS SP-29 handoff deadline, same boot, completed in-flight and new work", flush=True)



def cross_client_control(session, model):
    host = session.host
    first = session.submit("input-owner")
    name, release = model.take()
    require(name == "input-owner" and session.target() == first["prompt_id"], "no target for peer")
    queued = session.submit("input-next")
    require(queued["status"] == "queued", "no follow-up")
    release.set()
    marker, release = model.take()
    current = session.target()
    require(marker == "input-next" and current and current != first["prompt_id"], "run did not advance")
    abort = session.path + "/abort" + session.query
    def cancel(target, status):
        return host.request(abort, {}, headers={"X-CodeAgent-Expected-Run": target}, expect=(status,))
    cancel(first["prompt_id"], 409)
    cancel("", 400)
    require(session.target() == current, "stale cancellation reached the next run")
    require(cancel(current, 200) is True, "valid cancellation denied")
    release.set()
    eventually(lambda: session.target() is None, "interruption did not settle")
    cancel(current, 409)
    require("reply-input-owner" in session.history(), "old answer was lost")
    print("PASS SP-08/34 targeted cancel, stale and malformed requests refused, history retained", flush=True)


def recovery_scope(host, child, project, model, writers):
    """A model crash pauses only the abandoned submission, even across two restarts."""
    first = Session(host, project, "interrupted")
    peer = Session(host, project, "existing")
    other = project.parent / "other"
    other.mkdir()
    boot = host.connect()["instance_id"]
    first.submit("input-interrupted")
    marker, release = model.take()
    require(marker == "input-interrupted", "no in-flight model request")
    child.kill()
    child.wait(timeout=12)
    release.set()
    model.finish.set()

    def review(section, command="status", *args, ok=True):
        return host.command("workspace", section, command, "--workspace", str(project),
                            "--data-dir", str(host.root / "host"), *args, ok=ok)

    def paused():
        view = json.loads(review("recovery"))
        require(not view["pending"] and view["revision"] is None and not view["pending_manual"],
                "ordinary interruption quarantined the workspace")
        require(len(view["paused"]) == 1 and view["paused"][0]["session"] == first.sid,
                "lost the interrupted submission")
        return view["paused"][0]

    with subprocess.Popen(child.args, cwd=host.root, env=host.env, stdin=subprocess.DEVNULL,
                          stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as replacement:
        try:
            def ready():
                require(replacement.poll() is None, "replacement host exited")
                status = json.loads(host.command("status"))
                return status.get("boot_id") and status["boot_id"] != boot

            eventually(ready, "replacement not published", 45)
            client = host.connect()
            host.address, host.token = client["address"], client["token"]
            task = paused()
            args = ("--expected-revision", str(task["revision"]))
            review("recovery", "dismiss", *args, ok=False)
            sessions = [first, peer, Session(host, other, "different workspace")]
            sessions.extend(Session(host, project, f"new {i}") for i in range(writers))

            def run(index):
                session = sessions[index]
                text = f"input-new-{index}"
                session.submit(text)
                eventually(lambda: "reply-" + text in session.history(), "new prompt did not finish: " + text)
                require(model.seen.count(text) == 1, "new prompt replayed")

            with ThreadPoolExecutor(max_workers=min(8, len(sessions))) as pool:
                list(pool.map(run, range(len(sessions))))
            private = subprocess.run([host.exe, "-p", "input-private", "--model-address",
                                      f"127.0.0.1:{model.server_port}", "--model",
                                      "codeagent.provider.loopback-text/fixture"], cwd=project,
                                     env=host.env, timeout=60, capture_output=True)
            require(private.returncode == 0 and b"reply-input-private" in private.stdout,
                    "private execution affected by shared recovery")
            require(task == paused() and model.seen.count(marker) == 1, "original input replayed or lost")
        finally:
            if replacement.poll() is None:
                try:
                    host.command("stop")
                    replacement.wait(timeout=25)
                finally:
                    if replacement.poll() is None:
                        replacement.kill()
                        replacement.wait(timeout=12)

    review("quarantine", "clear", *args, ok=False)
    review("recovery", "resume", *args, ok=False)
    host.command("start", "--data-dir", str(host.root / "host"))
    client = host.connect()
    host.address, host.token = client["address"], client["token"]
    require(task == paused(), "second restart changed task scope")
    Session(host, project, "after clean restart").submit("input-after-restart")
    host.command("stop")
    require(json.loads(review("recovery", "dismiss", *args))["dismissed"] == 1, "review not settled")
    review("recovery", "dismiss", *args, ok=False)
    require(not json.loads(review("recovery"))["paused"], "stale review after dismissal")
    print(f"PASS model interruption, {len(sessions)} sessions completed, private -p, two restarts, "
          "offline single-task dismissal, no replay", flush=True)


def crash_and_reconnect(host, child, project, model):
    before = host.connect()
    require(not host.request("/api/v1/host/status")["execution_recovery"]["previous_shutdown_unconfirmed"],
            "clean exit was marked as a crash")
    with contextlib.closing(Subscription(host, project)) as stream:
        cursor = stream.cursor
        sid = host.session(project, "durable before kill")
        stream.read_until(sid)
    live = Session(host, project, "interrupted")
    live.submit("input-interrupted")
    marker, release = model.take()
    require(marker == "input-interrupted", "no in-flight crash marker")
    waiting = live.body("input-unapplied")
    waiting["queued"] = False
    receipt = host.request(live.prompt, waiting, expect=(202,))
    require(receipt["status"] == "queued" and "input-unapplied" not in model.seen,
            "steer should be waiting for the next turn")
    # Save a synced boundary in this test's private journal. Retain the newer
    # business DB at restart, modelling a crash between the two commits.
    events = host.root / "host" / "events"
    segment = sorted(events.glob("*.events"))[-1]
    watermark = segment.stat().st_size
    late = host.session(project, "committed after journal watermark")
    # Only the Popen handle created in fixture is eligible for fault injection.
    child.kill()
    child.wait(timeout=12)
    release.set()
    require(sorted(events.glob("*.events"))[-1] == segment and not segment.is_symlink() and
            segment.resolve().parent == events.resolve(), "test segment changed")
    require(segment.stat().st_size > watermark, "missing new journal entry")
    with segment.open("r+b") as fp:
        fp.truncate(watermark)
    after = host.connect()
    require(after["address"] == before["address"] and after["instance_id"] != before["instance_id"],
            "crash did not change owner on the same endpoint")
    host.token = after["token"]
    recovery = host.request("/api/v1/host/status")["execution_recovery"]
    require(recovery["needs_review"] >= 1 and model.seen.count(marker) == 1,
            "unsafe attempt was not held for review")
    require(recovery["previous_shutdown_unconfirmed"], "killed owner was counted as a clean shutdown")
    eventually(lambda: live.history().count("input-unapplied") == 1, "accepted steer lost at crash", 12)
    require("input-unapplied" not in model.seen, "steer triggered a second model execution")
    print("PASS SP-37 crash before steer consumption, one context entry, no repeated execution", flush=True)
    query = "?" + urlencode({"directory": str(project)})
    with contextlib.closing(Subscription(host, project, cursor)) as stream:
        stream.read_until(sid)
    rows = host.request("/api/v2/session" + query)
    for identifier in (sid, late):
        require(sum(x["id"] == identifier for x in rows) == 1, "durable row missing")
    print("PASS SP-09 retained earlier cursor, recovered later session from business store across journal gap", flush=True)
    host.request("/api/v2/session" + query, auth=False,
                 headers={"Authorization": "Bearer " + before["token"]}, expect=(401, 403))
    print("PASS SP-04/09/24 killed owner, stable endpoint, persisted row, replay and old-token refusal", flush=True)



def revoke_while_waiting(session, model):
    host = session.host
    host.request("/api/v2/web/start" + session.query, {})
    device, nonce = host.command("host", "web-code").decode().strip().split("|")
    headers = {"Origin": "http://" + host.address}
    credential = host.request("/api/v1/auth/browser/redeem", {"device_id": device, "nonce": nonce},
                              auth=False, headers=headers)
    headers.update({"Authorization": "Bearer " + credential["token"], "X-CodeAgent-CSRF": credential["csrf_token"]})
    body = session.body("input-tool")
    body["allowed_tools"] = [SHELL_TOOL]
    host.request(session.prompt, body, auth=False, headers=headers, expect=(202,))
    marker, release = model.take()
    require(marker == "input-tool", "model did not run")
    release.set()
    def pending():
        return next((r for r in host.request("/api/v2/permission" + session.query)
                     if r.get("sessionID") == session.sid), None)
    row = eventually(pending, "approval not published")
    host.request("/api/v1/auth/logout", {}, auth=False, headers=headers, expect=(200, 204))
    host.request(session.path + "/message" + session.query, auth=False, headers=headers, expect=(401, 403))
    host.request("/api/v2/permission/" + row["id"] + "/reply" + session.query,
                 {"reply": "once"}, expect=(200, 409, 410))
    def settled():
        while not model.calls.empty():
            _, resume = model.take()
            resume.set()
        return not session.target()
    eventually(settled, "revoked tool never settled", 30)
    require(not list(host.root.rglob("sp-start")) and not list(host.root.rglob("sp-finish")),
            "revoked tool mutated a file")
    print("PASS SP-13 logout invalidates browser reads and prevents executing a previously offered tool")


def tool_handoff(session, model, peer, before):
    host = session.host
    body = session.body("input-tool")
    body["allowed_tools"] = [SHELL_TOOL]
    host.request(session.prompt, body, expect=(202,))
    marker, release = model.take()
    require(marker == "input-tool", "wrong tool prompt")
    release.set()
    def pending():
        rows = host.request("/api/v2/permission" + session.query)
        return next((r for r in rows if r.get("sessionID") == session.sid), None)
    row = eventually(pending, "missing approval", 18)
    peer("late", "pair")
    peer("early", "approval")
    peer("late", "allow")
    host.request("/api/v2/permission/" + row["id"] + "/reply" + session.query, {"reply": "reject"}, expect=(409,))
    print("PASS SP-08/34 browser accepts once, late native rejection conflicts", flush=True)
    start = session.project / "sp-start"
    done = session.project / "sp-finish"
    eventually(start.exists, "approved tool did not start in its workspace", 12)
    with ThreadPoolExecutor(max_workers=1) as pool:
        issued = time.monotonic()
        switch = pool.submit(host.command, "host", "restart", ok=False)
        eventually(lambda: host.request("/api/v1/host/status")["phase"] == "Draining", "no drain", 6)
        peer("early", "tool", SHELL_TOOL)
        peer("late", "tool", SHELL_TOOL)
        switch.result(timeout=72)
    require(time.monotonic() - issued >= (59 if model.tool_delay == 68 else 1.7), "drain ended early")
    require(host.connect()["instance_id"] == before["instance_id"], "old host exited")
    require(not done.exists(), "write finished before drain")
    eventually(done.exists, "write did not complete", 14)
    marker, release = model.take()
    require(marker == "input-tool", "unexpected tool continuation")
    release.set()
    peer("early", "observe", "reply-input-tool")
    peer("late", "observe", "reply-input-tool")
    require(done.read_text().splitlines() == ["done"], "wrong number of tool effects")
    fresh = Session(host, session.project, "post-drain")
    fresh.submit("input-post-drain")
    marker, release = model.take()
    require(marker == "input-post-drain", "admission not restored")
    release.set()
    eventually(lambda: "reply-input-post-drain" in fresh.history(), "new work failed")
    print("PASS SP-29/32/33 dual web tool progress and write across failed handoff", model.tool_delay, flush=True)


def browser_clients(host, project, model, steer):
    import shutil
    node = shutil.which("node")
    require(node, "browser test requires Node and Playwright")
    title = "shared browser session"
    session = Session(host, project, title)
    host.request("/api/v2/web/start" + session.query, {})
    before = host.connect()
    browser = subprocess.Popen([node, str(Path(__file__).with_name("check_shared_peer.cjs"))],
                               stdin=subprocess.PIPE, stdout=subprocess.PIPE, encoding="utf-8")
    def peer(name, op, text=None):
        cmd = dict(op=op, name=name, origin="http://" + host.address, directory=str(project),
                   title=title, text=text)
        if op == "pair":
            cmd["code"] = host.command("host", "web-code").decode().strip()
        browser.stdin.write(json.dumps(cmd) + "\n")
        browser.stdin.flush()
        if op != "close":
            timer = threading.Timer(65, browser.terminate)
            timer.start()
            try:
                require(browser.stdout.readline().strip() == "ok", f"browser peer {name} failed at {op}")
            finally:
                timer.cancel()
    try:
        peer("early", "pair")
        if model.tool_delay:
            tool_handoff(session, model, peer, before)
            return
        if model.streaming:
            session.submit("input-stream")
            marker, release = model.take()
            require(marker == "input-stream", "missing stream")
            try:
                partial = ("草稿🌱" + "跨端进度" * 40) * 8
                def current():
                    view = host.request(session.path + "/progress" + session.query)
                    return view["draft"] and "".join(p["text"] for p in view["draft"]["parts"]) == partial
                eventually(current, "draft snapshot missing fragments", timeout=10)
                peer("early", "live", partial)
                peer("late", "pair")
                peer("late", "live", partial)
                peer("early", "reload")
                peer("early", "pair")
                peer("early", "live", partial)
                require(partial not in session.history(), "partial draft was treated as final")
            finally:
                release.set()
            for name in ("early", "late"):
                peer(name, "observe", partial + "末帧完成")
                peer(name, "idle")
            require(session.history().count(partial + "末帧完成") == 1, "missing or duplicated final text")
            print("PASS SP-12/32/33 two browsers, mid-stream join, reload, 8 UTF-8 fragments and exact final history", flush=True)
            peer("early", "close")
            return
        session.submit("input-接手")
        marker, release = model.take()
        require(marker == "input-接手", "active turn missing")
        peer("early", "observe", marker)
        peer("late", "pair")
        peer("late", "observe", marker)
        peer("late", "cancel")
        release.set()
        eventually(lambda: not session.target(), "browser cancellation did not settle")
        print("PASS SP-32/33/34 paired Chrome live and late join, UTF-8, authorized targeted cancellation", flush=True)
        if steer:
            session.submit("input-primary")
            marker, release = model.take()
            require(marker == "input-primary", "missing active turn")
            queued = session.submit("input-followup")
            require(queued["status"] == "queued", "new task was not queued")
            peer("early", "steer", "input-priority")
            release.set()
            for expected in ("input-priority", "input-followup"):
                marker, release = model.take()
                print("model received", marker, flush=True)
                require(marker == expected, "incorrect steering order")
                release.set()
            for name in ("early", "late"):
                for text in ("input-priority", "input-followup", "reply-input-followup"):
                    peer(name, "observe", text)
            print("PASS SP-36 native queued first, paired browser steer, both readers converge", flush=True)
        session.submit("input-handoff")
        marker, release = model.take()
        require(marker == "input-handoff", "second turn missing")
        for name in ("early", "late"):
            peer(name, "observe", marker)
        with ThreadPoolExecutor(max_workers=1) as pool:
            switch = pool.submit(host.command, "host", "restart")
            eventually(lambda: host.request("/api/v1/host/status").get("phase") == "Draining",
                       "owner did not drain", 6)
            release.set()
            switch.result(timeout=45)
        after = host.connect()
        require(after["address"] == before["address"] and after["instance_id"] != before["instance_id"],
                "no new owner at same endpoint")
        host.token = after["token"]
        for name in ("early", "late"):
            peer(name, "pair")
            peer(name, "observe", "reply-" + marker)
        require(model.seen.count(marker) == 1, "handoff replayed the prompt")
        print("PASS SP-28 two pages re-paired after restart, one in-flight response preserved", flush=True)
        peer("early", "close")
    finally:
        browser.stdin.close()
        browser.wait(timeout=20)
        browser.stdout.close()



def standalone_proof(host, project, model):
    import sqlite3
    def dump(directory):
        db = directory / "session_meta.db"
        require(db.is_file(), "missing session metadata")
        with contextlib.closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True)) as conn:
            require(conn.execute("pragma quick_check").fetchone()[0] == "ok", "invalid session metadata")
            records = "\n".join(conn.iterdump())
        transcripts = directory / ".cac" / "projects"
        return records, "\n".join(path.read_text(encoding="utf8") for path in transcripts.rglob("*.jsonl"))
    def launch(marker, *extra):
        return subprocess.Popen([host.exe, "-p", marker, "--model-address", f"127.0.0.1:{model.server_port}",
            "--model", "codeagent.provider.loopback-text/fixture", *extra],
            cwd=project, env=host.env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE)

    shared = Session(host, project, "shared owner")
    base = host.root / "host"
    identity = host.connect()["instance_id"]
    shared.submit("input-shared-concurrent")
    label, first = model.take()
    require(label == "input-shared-concurrent", "shared operation never reached the model")
    with launch("input-private-concurrent") as private:
        try:
            name, second = model.take()
            require(name == "input-private-concurrent", "private model request missing")
            require(not first.is_set(), "concurrency test was serialized")
            second.set()
            first.set()
            data, err = private.communicate(timeout=60)
            require(private.returncode == 0 and b"reply-input-private-concurrent" in data,
                    "private reply was not delivered")
        finally:
            first.set()
            if private.poll() is None:
                private.kill()
    eventually(lambda: "reply-input-shared-concurrent" in shared.history(), "shared did not finish")
    require(host.connect()["instance_id"] == identity, "private process stopped shared host")
    roots = list((base / "runs").glob("headless-*"))
    require(len(roots) == 1, "ambiguous private run")
    metadata = json.loads((roots[0] / "private-run-v1.json").read_text())
    require(metadata["reclaim_candidate"] and metadata["delivered_at"], "safe delivery missing marker")
    shared_meta, shared_records = dump(base)
    private_meta, private_records = dump(roots[0])
    private_id = metadata["accepted"]["session_id"]
    require(private_id not in shared_meta and shared.sid not in private_meta, "metadata crossed databases")
    require(private_id in private_records and shared.sid in shared_records, "missing owner transcripts")
    require("input-private-concurrent" not in shared_records and "input-shared-concurrent" in shared_records
            and "input-private-concurrent" in private_records and "input-shared-concurrent" not in private_records,
            "one of the databases contained the other owner's session")
    print("PASS SP-25/30 overlapping private and shared execution, both databases and delivery", flush=True)
    with launch("input-pipe-lost") as pipe:
        try:
            pipe.stdout.close()
            marker, release = model.take()
            require(marker == "input-pipe-lost", "pipe test did not reach model")
            release.set()
            pipe.wait(timeout=55)
        finally:
            if pipe.poll() is None:
                pipe.kill()
    retained, = set((base / "runs").glob("headless-*")) - set(roots)
    record = json.loads((retained / "private-run-v1.json").read_text())
    require(record["delivered_at"] is None and not record["reclaim_candidate"], "lost reply marked delivered")
    require("input-pipe-lost" in dump(retained)[1], "lost reply deleted private data")
    print("PASS SP-25 broken stdout retains result without marking it reclaimable", flush=True)


def release_pair(original, upgraded, root):
    first, second = Host(original, root), Host(upgraded, root)
    try:
        v1 = first.connect()
        old = json.loads(first.command("status"))
        v2 = second.connect()
        require(v1["address"] == v2["address"] and v1["instance_id"] != v2["instance_id"],
                "compatible restart policy did not switch the owner")
        running = json.loads(second.command("status"))
        require(running["running_version"] == running["installed_version"] != old["installed_version"],
                "distinct build versions required")
        reused = first.connect()
        require(reused["instance_id"] == v2["instance_id"], "compatible reuse changed service")
        mixed = json.loads(first.command("status"))
        require(mixed["installed_version"] == old["installed_version"]
                and mixed["running_version"] == running["installed_version"], "mixed version display missing")
        print("PASS SP-20 restart and reuse with two packages", mixed["installed_version"], mixed["running_version"])
    finally:
        first.command("stop")


def run():
    parser = argparse.ArgumentParser()
    parser.add_argument("exe", type=Path)
    parser.add_argument("--scratch", type=Path, required=True)
    parser.add_argument("--writers", type=int, default=4)
    parser.add_argument("--browser", action="store_true")
    parser.add_argument("--steer", action="store_true")
    parser.add_argument("--upgraded", type=Path)
    parser.add_argument("--previous-epoch", type=Path)
    parser.add_argument("--stream", action="store_true")
    parser.add_argument("--tool-delay", type=int, choices=[9, 68])
    parser.add_argument("--standalone", action="store_true")
    parser.add_argument("--recovery", action="store_true")
    parser.add_argument("--revoke", action="store_true")
    args = parser.parse_args()
    with temporary_project(args.scratch) as root, Model() as model:
        if args.upgraded:
            release_pair(args.exe.resolve(), args.upgraded.resolve(), root)
            return
        project = root / "project"
        project.mkdir()
        if args.previous_epoch:
            with fixture(args.previous_epoch.resolve(), root, model) as (host, child):
                next_host = Host(args.exe.resolve(), root)
                session = Session(host, project, "automatic upgrade")
                drain(session, model, next_host)
                original = host.connect()["instance_id"]
                model.finish.set()
                try:
                    client = next_host.connect()
                    require(client["instance_id"] != original and child.poll() is not None,
                            "incompatible host reused")
                    next_host.address, next_host.token = client["address"], client["token"]
                    session.host = next_host
                    require("reply-input-after-timeout" in session.history(), "history lost across switch")
                    require(next_host.session(project, "new epoch"), "new host did not accept writes")
                    print("PASS SP-21 mandatory execution epoch switch, timeout rollback and fresh write")
                finally:
                    next_host.command("stop")
            return
        model.streaming = args.stream
        model.tool_delay = 1 if args.revoke else args.tool_delay
        with fixture(args.exe.resolve(), root, model) as (host, child):
            if args.revoke:
                revoke_while_waiting(Session(host, project, "authorization"), model)
                return
            if args.recovery:
                recovery_scope(host, child, project, model, args.writers)
                return
            if args.standalone:
                standalone_proof(host, project, model)
                return
            if args.browser or args.stream or args.tool_delay:
                browser_clients(host, project, model, args.steer)
                return
            workspace_admission(host, project, model)
            concurrent_views(host, project, model)
            writers(Session(host, project, "fan in"), model, args.writers)
            lost_receipt(Session(host, project, "lost response"), model)
            cross_client_control(Session(host, project, "cross-client"), model)
            drain(Session(host, project, "handoff"), model)
            crash_and_reconnect(host, child, project, model)


if __name__ == "__main__":
    run()
