"""SP-18. Crash a temporary host with an unanswered real stdio MCP call.

The external service commits to its own SQLite database. The harness never
changes the host's journal or submits a second prompt.
"""
import argparse
import contextlib
import json
import sqlite3
import subprocess
import sys
import time
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler
from pathlib import Path

from check_shared_execution import temporary_project, Host, Model, Session, eventually, require

TOOL = "mcp__ledger__increment"
PROMPT = "input-ledger"
OPAQUE = "input-opaque"
REQUESTS = {PROMPT: (TOOL, "ledger-call"), OPAQUE: ("mcp__opaque__increment", "opaque-call")}
PROTOCOL = "codeagent/receipts"
LOOKUP = PROTOCOL + "/lookup"
RETRY = PROTOCOL + "/retry"
CASES = ("smoke", "completed", "retry", "no-retry", "timeout", "wrong-key",
         "wrong-digest", "wrong-authority", "wrong-tool", "unknown", "unsupported", "disabled",
         "changed-peer", "changed-schema", "downgraded", "delayed", "retry-lost", "revoked-retry",
         "revoked-device", "work-item", "same-workspace")
RETRYABLE = {"retry", "retry-lost"}
NO_RETRY = {"no-retry", "downgraded", "revoked-retry", "revoked-device", "work-item"}
RESERVED = RETRYABLE | NO_RETRY
UNTRUSTED = {"changed-peer", "changed-schema"}
LEGACY = {"smoke", "unsupported", "disabled"}


def operation(params):
    # rmcp decorates requests with standard transport metadata. No extra
    # application fields (in particular tool arguments) are allowed on recovery.
    fields = dict(params)
    meta = fields.pop("_meta", {})
    require(set(meta) <= {"progressToken", "io.modelcontextprotocol/protocolVersion",
                          "io.modelcontextprotocol/clientInfo", "io.modelcontextprotocol/clientCapabilities"},
            "unexpected transport metadata " + repr(list(meta)))
    return fields


def rpc(ledger, case, method, params):
    recovering = ledger.execute("SELECT EXISTS(SELECT 1 FROM reservations)").fetchone()[0]
    if method == "initialize":
        if recovering and case == "delayed":
            time.sleep(0.4)
        capabilities = {"tools": {}}
        if case not in ("smoke", "unsupported"):
            capabilities["experimental"] = {PROTOCOL: {
                "version": 1, "authority": "ledger-v2" if recovering and case == "changed-peer" else "ledger-v1",
                "tools": {"increment": {"idempotent": not (recovering and case == "downgraded")}},
            }}
        return {"protocolVersion": params["protocolVersion"], "capabilities": capabilities,
                "serverInfo": {"name": "ledger", "version": "1.0"}}
    if method == "tools/list":
        kind = "number" if recovering and case == "changed-schema" else "integer"
        return {"tools": [{"name": "increment", "description": "Increment a test counter",
                           "inputSchema": {"type": "object", "properties": {"by": {"type": kind}},
                                           "required": ["by"]}}]}
    if method not in ("tools/call", LOOKUP, RETRY):
        raise ValueError("unrecognized method")
    # Keep an audit of all dispatches, even if the caller supplied a bad key.
    with ledger:
        ledger.execute("INSERT INTO audit VALUES (?, ?, ?)", (method, json.dumps(params), time.monotonic()))
    with ledger:
        if method == "tools/call":
            require(params["name"] == "increment" and params["arguments"] == {"by": 1}, "wrong call")
            identity = params.get("_meta", {}).get(PROTOCOL)
            key = identity["key"] if identity else "legacy"
            ledger.execute("INSERT OR IGNORE INTO reservations VALUES (?, ?, ?)",
                           (key, json.dumps(identity), params["arguments"]["by"]))
            if case not in RESERVED:
                ledger.execute("INSERT OR IGNORE INTO effects SELECT id, amount FROM reservations WHERE id=?",
                               (key,))
            # The journal must still be waiting for tools/call when the owner dies.
            if case == "smoke":
                return {"content": [{"type": "text", "text": "applied-once"}]}
            return None
        # Only the original, durably reserved operation can be executed. No new
        # tool arguments or amounts are accepted from the recovery request.
        params = operation(params)
        key = params.get("key")
        row = ledger.execute("SELECT identity FROM reservations WHERE id=?", (key,)).fetchone()
        require(row and json.loads(row[0]) == params, "not the original operation")
        if method == RETRY:
            ledger.execute("INSERT OR IGNORE INTO effects SELECT id, amount FROM reservations WHERE id=?",
                           (key,))
        if case == "timeout" or (case == "retry-lost" and method == RETRY):
            return None
        if case == "unknown":
            return {**params, "state": "unknown"}
        effect = ledger.execute("SELECT amount FROM effects WHERE id=?", (key,)).fetchone()
        if not effect:
            return {**params, "state": "not_executed"}
        response = {**params, "state": "completed", "output": f"count={effect[0]}"}
        if case.startswith("wrong-"):
            field = case.removeprefix("wrong-")
            value = response[field]
            response[field] = ("0" if value[0] != "0" else "1") + value[1:]
        return response


def server(db, case):
    with contextlib.closing(sqlite3.connect(db)) as ledger:
        for line in sys.stdin:
            request = json.loads(line)
            if "id" not in request:
                continue
            try:
                result = rpc(ledger, case, request["method"], request.get("params", {}))
            except (AssertionError, KeyError, ValueError):
                reply = {"error": {"code": -32602, "message": "invalid request"}}
            else:
                if result is None:
                    continue  # Withhold the response; EOF still releases the child.
                reply = {"result": result}
            print(json.dumps({"jsonrpc": "2.0", "id": request["id"], **reply}), flush=True)


class LedgerModel(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        messages = request["messages"]
        answer = {"role": "assistant", "content": "done"}
        marker = next((m["content"] for m in messages if m.get("role") == "user"
                       and isinstance(m.get("content"), str) and m["content"] in REQUESTS), None)
        if marker and not any(
                marker in str(messages) for marker in ("You will generate a short title",
                                                       "You predict what the user will type next")):
            tools = [t["function"]["name"] for t in request.get("tools", [])]
            results = [m.get("content") for m in messages if m["role"] == "tool"]
            self.server.seen.append(results)
            if not results:
                tool, call = REQUESTS[marker]
                require(tool in tools, "model did not receive the MCP schema " + str(tools))
                answer = {"role": "assistant", "content": None, "tool_calls": [{
                    "id": call, "type": "function",
                    "function": {"name": tool, "arguments": json.dumps({"by": 1})}
                }]}
        payload = json.dumps({
            "choices": [{"message": answer, "finish_reason": "tool_calls" if "tool_calls" in answer else "stop"}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
        }).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        with contextlib.suppress(ConnectionError):
            self.end_headers()
            self.wfile.write(payload)


def provision(exe, root, case):
    host = Host(exe, root)
    storage = root / "host"
    storage.mkdir()
    host.env.update(HOME=str(root), USERPROFILE=str(root), ENABLE_TOOL_SEARCH="false",
                    CODEAGENT_MODEL_TOKEN="local-fixture-only")
    # The launcher creates the discovery key and reserves an endpoint once.
    policy = storage / "host.json"
    try:
        before = host.connect()
        host.address = before["address"]
        host.boot = before["instance_id"]
        policy.write_text('{"host":{"idle_exit_enabled":true,"idle_grace_seconds":0}}')
        eventually(lambda: not json.loads(host.command("status"))["running"], "provisioning idle exit")
    except BaseException:
        with contextlib.suppress(Exception):
            host.command("stop")
        raise

    def peer(name, behavior):
        return {"type": "stdio", "command": sys.executable,
                "args": ["-B", str(Path(__file__).resolve()), "--stdio", str(root / (name + ".db")), behavior]}

    peers = {"ledger": peer("ledger", case)}
    if case == "same-workspace":
        peers = {"ledger": peer("ledger", "retry"), "opaque": peer("opaque", "unsupported")}
    (root / ".mcp.json").write_text(json.dumps({"mcpServers": peers}))
    grants = [] if case in ("smoke", "disabled") else [{
        "server": "ledger", "tool": "increment", "authority": "ledger-v1", "retry": case != "no-retry"
    }]
    policy.write_text(json.dumps({"host": {"drain_seconds": 2}, "recovery": {"mcp_receipts": grants}}))
    return host


@contextlib.contextmanager
def boot(host, model):
    child = subprocess.Popen([
        host.exe, "resident-run", "--disable-update", "--bind", "127.0.0.1:0",
        "--data-dir", str(host.root / "host"), "--model-address", f"127.0.0.1:{model.server_port}",
        "--model", "fixture",
    ], cwd=host.root, env=host.env, stdin=subprocess.DEVNULL,
       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        def ready():
            require(child.poll() is None, "MCP host exited during startup")
            status = json.loads(host.command("status"))
            return status.get("boot_id") and status["boot_id"] != host.boot

        eventually(ready, "MCP host not published", 45)
        client = host.connect()
        require(client["address"] == host.address and client["instance_id"] != host.boot,
                "recovery owner did not take over the original endpoint")
        host.boot = client["instance_id"]
        host.token = client["token"]

        def connected():
            entry = host.request("/api/v2/mcp").get("ledger", {})
            require(entry and entry.get("status") != "failed", "MCP unavailable " + repr(entry))
            return entry.get("status") == "connected"

        eventually(connected, "MCP ledger did not connect")
        yield child
    except BaseException:
        # A dropped RPC is expected to be waiting. A graceful stop would wait
        # on that call and could mask the fixture's original assertion.
        if child.poll() is None:
            child.kill()
            child.wait(timeout=12)
        raise
    finally:
        if child.poll() is None:
            try:
                host.command("stop")
                child.wait(timeout=15)
            finally:
                if child.poll() is None:
                    child.kill()
                    child.wait(timeout=10)


def dispatch(session, ledger, model, case, marker=PROMPT):
    host = session.host
    start = len(model.seen)
    headers = {}
    if case == "work-item":
        work = host.request("/api/v2/work-items" + session.query,
                            {"source_session": session.sid, "title": "MCP approval"})
        session.sid = work["session_id"]
        session.path = "/api/v2/session/" + session.sid
        session.prompt = session.path + "/prompt_async" + session.query
        headers = {"X-CodeAgent-Activation": work["activation"], "Idempotency-Key": "reserved"}
        body = {"parts": [{"type": "text", "text": PROMPT}], "queued": True}
    else:
        body = session.body(marker)
        body["allowed_tools"] = [REQUESTS[marker][0]]
    host.request(session.prompt, body, headers=headers, expect=(202,))

    def dispatched():
        for row in host.request("/api/v2/permission" + session.query):
            if row.get("sessionID") == session.sid:
                host.request("/api/v2/permission/" + row["id"] + "/reply" + session.query,
                             {"reply": "once"}, headers=headers, expect=(200, 204))
        calls = model.seen[start:]
        require(len(calls) < 2 or "applied-once" in str(calls[1]), "tool error " + repr(calls))
        return ledger.execute("SELECT identity FROM reservations").fetchall()

    rows = eventually(dispatched, "MCP call not dispatched")
    require(len(rows) == 1, "unexpected initial operations")
    return json.loads(rows[0][0])


def check_ledger(ledger, identity, methods, count):
    rows = ledger.execute("SELECT method, params FROM audit ORDER BY rowid").fetchall()
    actual = [method for method, _ in rows]
    require(actual == ["tools/call", *methods], "unexpected dispatch trace " + repr(actual))
    for _, params in rows[1:]:
        request = operation(json.loads(params))
        require(request == identity, "recovery substituted the original receipt " + repr(list(request)))
    total = ledger.execute("SELECT COUNT(*), coalesce(sum(amount),0) FROM effects").fetchone()
    require(total == (count, count), "duplicate or missing external effect " + repr(total))


def journal(host, sid):
    database = host.root / "host" / "execution-recovery.db"
    with contextlib.closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)) as db:
        evidence = db.execute("SELECT call,state FROM evidence WHERE session=?", (sid,)).fetchall()
        require(len(evidence) == 1, "missing or duplicate tool evidence")
        rows = db.execute("SELECT name FROM sqlite_master WHERE name='external_effects'").fetchall()
        external = db.execute("SELECT op_key,digest,call,state,output FROM external_effects").fetchall() if rows else []
        return evidence[0], external


def initialize(ledger):
    ledger.executescript("""
        CREATE TABLE audit(method TEXT, params TEXT, observed REAL);
        CREATE TABLE reservations(id TEXT PRIMARY KEY, identity TEXT, amount INTEGER);
        CREATE TABLE effects(id TEXT PRIMARY KEY, amount INTEGER);
    """)

def same_workspace(host, model, ledger, opaque):
    # The first operation is eligible for retry by itself. The second session
    # leaves an unrelated, unverifiable write in the very same workspace.
    with boot(host, model) as child:
        eventually(lambda: host.request("/api/v2/mcp").get("opaque", {}).get("status") == "connected",
                   "second MCP service unavailable")
        reserved = Session(host, host.root, "reserved operation")
        waiting = Session(host, host.root, "unconfirmed write")
        identity = dispatch(reserved, ledger, model, "retry")
        require(identity and dispatch(waiting, opaque, model, "unsupported", OPAQUE) is None,
                "mismatched reservation or unsupported metadata")
        check_ledger(ledger, identity, [], 0)
        check_ledger(opaque, None, [], 1)
        require(all(journal(host, s.sid)[0][1] == "started" for s in (reserved, waiting)),
                "both sessions must have an outstanding tool")
        child.kill()
        child.wait(timeout=12)

    with boot(host, model):
        check_ledger(ledger, identity, [LOOKUP], 0)
        check_ledger(opaque, None, [], 1)
        require(model.seen == [[], []], "duplicate model input")
        status = host.request("/api/v1/host/status")["execution_recovery"]
        require(status["needs_review"] == 2 and status["unresolved_tools"] == 1, repr(status))
        require(journal(host, reserved.sid)[0][1] == "not_executed", "retried despite unresolved write")
        require(journal(host, waiting.sid)[0][1] == "started", "opaque effect falsely confirmed")
        require(status["paused"] == 1 and status["quarantined_workspaces"] == 1, repr(status))
        print("PASS SP-18 same-workspace, one paused input, one opaque effect, zero retries, workspace isolated",
              flush=True)


def exercise(exe, root, model, ledger, case):
    model.RequestHandlerClass = LedgerModel
    initialize(ledger)
    if case == "same-workspace":
        with contextlib.closing(sqlite3.connect(root / "opaque.db")) as opaque:
            initialize(opaque)
            return same_workspace(provision(exe, root, case), model, ledger, opaque)
    host = provision(exe, root, case)
    with boot(host, model) as child:
        session = Session(host, root, "MCP receipts")
        identity = dispatch(session, ledger, model, case)
        initial = int(case not in RESERVED)
        check_ledger(ledger, identity, [], initial)
        if case == "smoke":
            eventually(lambda: "done" in session.history(), "no assistant completion")
            require(len(model.seen) == 2 and "applied-once" in str(model.seen[1]), "tool response missing")
            check_ledger(ledger, identity, [], 1)
            print("PASS SP-18 model to stdio MCP to SQLite and back, one effect", flush=True)
            return
        evidence, external = journal(host, session.sid)
        call, state = evidence
        require(state == "started" and model.seen == [[]], "call was not interrupted in flight")
        if case in LEGACY:
            require(identity is None and not external, "untrusted server received receipt metadata")
        else:
            require(isinstance(identity, dict) and set(identity) == {"key", "digest", "tool", "authority"},
                    "missing or malformed receipt metadata")
            require(identity["tool"] == "increment" and identity["authority"] == "ledger-v1"
                    and identity["key"] and identity["digest"], "receipt not bound to the expected peer")
            require(external == [(identity["key"], identity["digest"], call, "pending", None)],
                    "missing write-ahead receipt")
        if case == "revoked-device":
            host.request("/api/v1/auth/logout", {}, expect=(204,))
            host.request("/api/v1/host/status", expect=(401, 403))
        child.kill()
        child.wait(timeout=12)

    if case == "revoked-retry":
        config = host.root / "host" / "host.json"
        policy = json.loads(config.read_text())
        policy["recovery"]["mcp_receipts"][0]["retry"] = False
        config.write_text(json.dumps(policy))

    methods = [] if case in LEGACY | UNTRUSTED else [LOOKUP]
    if case in RETRYABLE:
        methods.append(RETRY)
    expected = "started" if case in LEGACY else "unknown"
    if case in ("completed", "delayed", "retry"):
        expected = "completed"
    elif case in NO_RETRY:
        expected = "not_executed"
    with boot(host, model) as replacement:
        if case in ("timeout", "retry-lost"):
            observed = ledger.execute("SELECT max(observed) FROM audit").fetchone()[0]
            elapsed = time.monotonic() - observed
            require(1.4 < elapsed < 15, "receipt query did not respect the timeout")
        inspect(session, ledger, model, call, identity, methods, expected, case)
        if case == "retry-lost":
            replacement.kill()
            replacement.wait(timeout=12)
    if case == "retry-lost":
        # The peer committed retry, then dropped its response. The next owner
        # must query only, even though the exact same request would be safe.
        with boot(host, model):
            inspect(session, ledger, model, call, identity, methods + [LOOKUP], "completed", case)


def inspect(session, ledger, model, call, identity, methods, expected, case):
    host = session.host
    recovery = host.request("/api/v1/host/status")["execution_recovery"]
    evidence, external = journal(host, session.sid)
    count = int(case not in NO_RETRY)
    check_ledger(ledger, identity, methods, count)
    require(model.seen == [[]] and session.history().count(PROMPT) == 1,
            "recovery resubmitted the original model input")
    require(evidence == (call, expected), f"expected {expected} evidence, got {evidence[1]}")
    require(recovery["needs_review"] == 1 and recovery["unresolved_tools"] == int(expected in ("unknown", "started")),
            "incorrect recovery state " + repr(recovery))
    view = json.loads(host.command("workspace", "quarantine", "status", "--workspace", str(session.project),
                                   "--data-dir", str(host.root / "host")))
    unsafe = expected in ("started", "unknown")
    records = view["pending"] if unsafe else view["paused"]
    require(len(records) == 1 and records[0]["session"] == session.sid
            and not (view["paused"] if unsafe else view["pending"])
            and (view["revision"] is not None) == unsafe,
            "recovery scope disagrees with tool evidence")
    if case in LEGACY:
        require(not external and not view.get("external_effects"), "unsupported receipt was accepted")
    else:
        output = "count=1" if expected == "completed" else None
        require(external == [(identity["key"], identity["digest"], call, expected, output)],
                "incorrect external receipt disposition")
        identity_fields = {k: records[0][k] for k in ("session", "submission", "attempt")}
        want = {**identity_fields, "call": call, "server": "ledger", "tool": "increment",
                "state": expected, "output": output}
        require(view["external_effects"] == [want], "quarantine CLI does not match the receipt")
        require(not any(identity[k] in json.dumps(view) for k in ("key", "digest")), "receipt key exposed")
    print(f"PASS SP-18 {case}, lookups={methods.count(LOOKUP)}, retries={methods.count(RETRY)}, "
          f"effects={count}, evidence={expected}", flush=True)


def main():
    if len(sys.argv) == 4 and sys.argv[1] == "--stdio":
        return server(sys.argv[2], sys.argv[3])
    parser = argparse.ArgumentParser()
    parser.add_argument("exe", type=Path)
    parser.add_argument("scratch", type=Path)
    parser.add_argument("--case", action="append", choices=CASES)
    parser.add_argument("--jobs", type=int, default=1)
    args = parser.parse_args()

    def run(case):
        with temporary_project(args.scratch) as root, Model() as model:
            with contextlib.closing(sqlite3.connect(root / "ledger.db")) as ledger:
                try:
                    exercise(args.exe.resolve(), root, model, ledger, case)
                except Exception as error:
                    error.add_note(f"SP-18 {case}")
                    print(f"FAIL SP-18 {case}: {error}", flush=True)
                    raise

    with ThreadPoolExecutor(max_workers=args.jobs) as pool:
        list(pool.map(run, args.case or CASES))


if __name__ == "__main__":
    main()
