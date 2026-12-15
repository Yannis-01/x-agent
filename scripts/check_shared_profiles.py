"""SP-31. Exercise two independent model servers and credentials on one shared host."""
import argparse
import json
import secrets
import tempfile
import threading
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from check_shared_execution import Host, Session, eventually, require


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        server = self.server
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        def texts(content):
            if isinstance(content, str):
                yield content
            elif isinstance(content, list):
                for part in content:
                    if isinstance(part, dict) and isinstance(part.get("text"), str):
                        yield part["text"]

        markers = [text for m in request["messages"] if m["role"] == "user"
                   for text in texts(m.get("content")) if text.startswith("input-")]
        valid = (self.headers.get("Authorization") == "Bearer " + server.key
                 and request.get("model") == server.model and not request.get("tools")
                 and all(m.startswith("input-" + server.scope) for m in markers))
        server.checks.append(valid)
        if not valid:
            self.send_error(403)
            return
        text = "auxiliary"
        if markers and not any(s in str(request["messages"]) for s in (
            "You will generate a short title", "You predict what the user will type next",
        )):
            server.seen.append(markers[-1])
            server.entered.set()
            if not server.release.wait(80):
                self.send_error(504)
                return
            text = "reply-" + server.name + "-" + markers[-1]
        payload = json.dumps({
            "choices": [{"message": {"role": "assistant", "content": text}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
        }).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)


class Endpoint(ThreadingHTTPServer):
    def __init__(self, name, scope):
        super().__init__(("127.0.0.1", 0), Handler)
        self.name, self.scope = name, scope
        self.key = secrets.token_hex(24)
        self.model = "fixture-" + name
        self.env = "CODEAGENT_SESSION_PROFILE_" + name.upper()
        self.checks, self.seen = [], []
        self.entered, self.release = threading.Event(), threading.Event()
        self.thread = threading.Thread(target=self.serve_forever, daemon=True)
        self.thread.start()

    def definition(self, revision=1):
        return dict(revision=revision, owner="local-user", address=f"127.0.0.1:{self.server_port}", model=self.model,
                    credential_ref={"fixture_env": self.env})

    def __exit__(self, *args):
        self.release.set()
        self.shutdown()
        self.thread.join()
        super().__exit__(*args)


def connect(host):
    client = host.connect()
    host.address = client["address"]
    host.token = client["token"]
    return client["instance_id"]


def submit(session, marker, expect=(202,), headers=None, **options):
    body = {"queued": True, "parts": [{"type": "text", "text": marker}], **options}
    return session.host.request(session.prompt, body, headers=headers, auth=headers is None, expect=expect)


def exercise(exe, root, first, second, rotated):
    host = Host(exe, root)
    storage = root / "host"
    project = root / "project"
    project.mkdir()
    extensions = root / "extensions"
    extensions.mkdir()
    for name in ("CODEAGENT_MODEL_TOKEN", "CODEAGENT_MODEL_ADDRESS", "CODEAGENT_SIDECAR_EXTENSIONS"):
        host.env.pop(name, None)
    host.env["CODEAGENT_SIDECAR_EXTENSIONS_DIR"] = str(extensions)
    sidecar = Path(__file__).resolve().parents[1] / "crates/core/bootstrap/tests/fixtures/session_profile_sidecar.mjs"
    host.env["CODEAGENT_SIDECAR_RUNTIME"] = str(sidecar)
    trace = extensions / "routing.ndjson"

    def records():
        return [json.loads(line) for line in trace.read_text().splitlines()] if trace.exists() else []
    endpoints = (first, second, rotated)
    # Reusing a model ID must not alias its provider or credential generation.
    rotated.model = first.model
    host.env.update({server.env: server.key for server in endpoints})
    host.env.pop("CODEAGENT_SESSION_PROFILE_ABSENT", None)
    connect(host)
    try:
        a, b, missing, extension, foreign = [Session(host, project, name)
                                             for name in ("alpha", "beta", "missing", "global", "private")]
        host.command("stop")
        eventually(lambda: not json.loads(host.command("status"))["running"], "owner did not stop")
        path = storage / "session-profiles.json"
        expected = {"alpha": a.sid, "beta": b.sid}
        for name, sid in {**expected, "unbound": "none"}.items():
            (extensions / (name + ".mjs")).write_text("export const matches = sid => sid === " + json.dumps(sid))
        profiles = {
            "a": dict(first.definition(), extensions=["alpha"]),
            "b": dict(second.definition(), extensions=["beta"]),
            "private": dict(first.definition(), owner="someone-else"),
            "rotated": rotated.definition(2),
            "missing": dict(first.definition(), credential_ref={"fixture_env": "CODEAGENT_SESSION_PROFILE_ABSENT"}),
            "global": dict(first.definition(), extensions=["process-global"]),
        }
        config = dict(profiles=profiles, sessions={a.sid: "a", b.sid: "b", missing.sid: "missing",
                                                    extension.sid: "global", foreign.sid: "private"})
        path.write_text(json.dumps(config))
        host.command("start", "--data-dir", str(storage))
        boot = connect(host)
        with ThreadPoolExecutor(max_workers=2) as pool:
            calls = [pool.submit(submit, session, marker)
                     for session, marker in ((a, "input-a1"), (b, "input-b1"))]
            for call in calls:
                require(call.result()["status"] == "started", "profile was not admitted")
        eventually(lambda: first.entered.is_set() and second.entered.is_set(),
                   "models did not overlap or authorization failed")
        eventually(lambda: {r["plugin"] for r in records() if r["method"] == "event/notify"} == set(expected),
                   "the two extensions never received their session events")
        # The bridge loads registered extensions on the first session turn.
        loads = [r for r in records() if r["method"] == "plugin/load"]
        require(len(loads) == 2 and {r["plugin"]: r["sessions"] for r in loads}
                == {k: [v] for k, v in expected.items()}, "extension grants missing or too broad")
        require(not any(r["capabilities"] or r["leaked"] for r in loads), "ambient SDK or provider authority")
        submit(missing, "input-never", (503,), system="rejected-system")
        submit(extension, "input-never", (503,))
        submit(a, "input-never", (409,), tools={"Read": True})
        submit(a, "input-never", (409,), model={
            "providerID": "codeagent.provider.loopback-text", "modelID": second.model,
        })
        require(missing.history() == extension.history() == [], "denied input persisted")
        config["sessions"][a.sid] = "rotated"
        changed = path.with_suffix(".next")
        changed.write_text(json.dumps(config))
        changed.replace(path)
        submit(a, "input-never", (409,))
        for endpoint in endpoints:
            endpoint.release.set()
        eventually(lambda: a.history() == ["input-a1", "reply-alpha-input-a1"]
                   and b.history() == ["input-b1", "reply-beta-input-b1"], "running identity changed")
        require(connect(host) == boot, "host restarted while running")
        eventually(lambda: not a.target() and not b.target(), "prior run did not finish")
        # The browser and the native client belong to the same account.
        device, nonce = host.command("host", "web-code").decode().strip().split("|")
        headers = {"Origin": "http://" + host.address}
        browser = host.request("/api/v1/auth/browser/redeem", {"device_id": device, "nonce": nonce},
                               auth=False, headers=headers)
        headers.update({"Authorization": "Bearer " + browser["token"],
                        "X-CodeAgent-CSRF": browser["csrf_token"]})
        submit(foreign, "input-never", (403, 503), headers=headers)
        submit(foreign, "input-never", (403, 503))
        before = len(records())
        submit(a, "input-a2")
        submit(b, "input-b2", headers=headers)
        eventually(lambda: a.history()[-1:] == ["reply-rotated-input-a2"]
                   and b.history()[-1:] == ["reply-beta-input-b2"], "wrong binding after rotation")
        require(connect(host) == boot, "hot rotation restarted the host")
        routed = records()
        require(all(row.get("valid", True) for row in routed), "foreign extension observed a session")
        require({r["plugin"] for r in routed[before:]} == {"beta"}, "removed extension retained authority")
        # A key reference cannot be replaced in place, even using the same model identifier.
        profiles["rotated"]["credential_ref"] = profiles["b"]["credential_ref"]
        changed.write_text(json.dumps(config))
        changed.replace(path)
        submit(a, "input-never", (503,))
        require(first.seen == ["input-a1"] and second.seen == ["input-b1", "input-b2"]
                and rotated.seen == ["input-a2"], "request crossed profile boundary")
        require(all(s.checks and all(s.checks) for s in endpoints), "model, token or tool leak")
    finally:
        for server in endpoints:
            server.release.set()
        host.command("stop")
    for item in root.rglob("*"):
        if item.is_file():
            data = item.read_bytes()
            require(all(server.key.encode() not in data for server in endpoints), "credential persisted")
    print("PASS SP-31 concurrent session profiles, credential isolation, browser authorization, scoped extension grants, "
          "in-flight pinning, rotated identity, no secrets in storage")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exe", type=Path)
    parser.add_argument("--scratch", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(dir=args.scratch, prefix="sp31-") as root:
        with Endpoint("alpha", "a") as first, Endpoint("beta", "b") as second, Endpoint("rotated", "a") as rotated:
            exercise(args.exe.resolve(), Path(root), first, second, rotated)


if __name__ == "__main__":
    main()
