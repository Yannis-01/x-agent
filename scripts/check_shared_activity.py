"""SP-39. Hold a real team member and a background subagent across a host handoff."""
import argparse
import contextlib
import json
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler
from pathlib import Path

from check_shared_execution import Model, Session, eventually, fixture, require


class ActivityModel(BaseHTTPRequestHandler):
    """A deterministic local model. All tools, registries and the host are real."""

    def log_message(self, *args):
        pass

    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        messages = request["messages"]
        tools = {item["function"]["name"] for item in request.get("tools", [])}
        reply = {"role": "assistant", "content": "done"}
        if not any(text in str(messages) for text in (
                "You will generate a short title", "You predict what the user will type next")):
            # Tool arguments also contain the child prompt. Only a user message
            # proves that the child actually reached its own model call.
            user = str([item.get("content") for item in messages if item.get("role") == "user"])
            actor = next((key for key in ("member", "child", "team", "agent")
                          if "input-39-" + key in user), None)
            if actor in self.server.busy:
                self.server.busy[actor].set()
                while not self.server.release[actor].wait(0.05) and not self.server.finish.is_set():
                    pass
            elif actor:
                with self.server.stage_lock:
                    step = self.server.stages.get(actor, 0)
                    self.server.stages[actor] = step + 1

                def tool(name, /, **arguments):
                    require(name in tools, "missing tool " + name)
                    return {"role": "assistant", "content": None, "tool_calls": [{
                        "id": f"sp39-{actor}-{step}", "type": "function",
                        "function": {"name": name, "arguments": json.dumps(arguments)},
                    }]}

                if actor == "team" and step == 0:
                    reply = tool("TeamCreate", name="fixture-team", description="activity")
                elif actor == "team" and step == 1:
                    reply = tool("Agent", description="member", prompt="input-39-member",
                                 team_name="fixture-team", member_name="alice")
                elif actor == "agent" and step == 0:
                    reply = tool("Agent", description="worker", prompt="input-39-child",
                                 run_in_background=True)
        body = json.dumps({
            "choices": [{"message": reply, "finish_reason": "tool_calls" if "tool_calls" in reply else "stop"}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
        }).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        with contextlib.suppress(ConnectionError):
            self.end_headers()
            self.wfile.write(body)


def exercise(host, child, project, model, first):
    owners = [Session(host, project, name) for name in ("team", "agent")]

    def activity():
        return host.request("/api/v1/host/status")["activity"]

    def sample():
        for row in host.request("/api/v2/permission" + owners[0].query):
            if row.get("sessionID") in [owner.sid for owner in owners]:
                host.request("/api/v2/permission/" + row["id"] + "/reply" + owners[0].query,
                             {"reply": "once"}, expect=(200, 409, 410))
        return activity()

    for owner, label, held in zip(owners, ("team", "agent"), ("member", "child")):
        body = owner.body("input-39-" + label)
        body["allowed_tools"] = ["TeamCreate", "Agent"]
        host.request(owner.prompt, body, expect=(202,))
        eventually(lambda: sample() and model.busy[held].is_set(), "did not start " + held)

    both = activity()
    require(both["running_members"] == 1 and both["live_jobs"] == 2
            and both["active_agents"] >= 2, "incorrect combined activity")
    print("PASS SP-39 team member and background subagent both reached the model", both, flush=True)
    before = host.connect()["instance_id"]
    with ThreadPoolExecutor(max_workers=1) as pool:
        pending = pool.submit(host.command, "host", "restart", ok=False)
        eventually(lambda: host.request("/api/v1/host/status")["phase"] == "Draining",
                   "restart did not enter draining", 6)
        require(activity()["live_jobs"] == 2, "handoff dropped a live job")
        pending.result(timeout=12)
    require(host.connect()["instance_id"] == before, "drain deadline switched the host")
    print("PASS SP-39 two active jobs held the handoff, timeout kept the same host", flush=True)

    policy = host.root / "host" / "host.json"
    policy.write_text('{"host":{"idle_exit_enabled":true,"idle_grace_seconds":0,"drain_seconds":2}}')
    time.sleep(2)
    require(child.poll() is None, "idle exit while both children active")
    model.release[first].set()
    remaining = "child" if first == "member" else "member"
    eventually(lambda: sample()["live_jobs"] == 1, "first job did not settle")
    time.sleep(2)
    require(child.poll() is None, "idle exit while one child active")
    last = activity()
    require(last["live_jobs"] == 1 and last["running_members"] == int(remaining == "member"),
            "incorrect remaining activity")
    print("PASS SP-39 clients disconnected, released", first, "and retained", remaining, flush=True)
    model.release[remaining].set()
    eventually(lambda: child.poll() is not None, "idle exit missing after last release")
    require(child.returncode == 0, "unexpected service exit")
    print("PASS SP-39 configured idle shutdown after final task", flush=True)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("exe", type=Path)
    parser.add_argument("scratch", type=Path)
    args = parser.parse_args()
    for first in ("member", "child"):
        with tempfile.TemporaryDirectory(dir=args.scratch.resolve()) as scratch, Model() as model:
            model.RequestHandlerClass = ActivityModel
            model.stages = {}
            model.stage_lock = threading.Lock()
            model.release = {key: threading.Event() for key in ("member", "child")}
            model.busy = {key: threading.Event() for key in model.release}
            root = Path(scratch)
            project = root / "project"
            project.mkdir()
            with fixture(args.exe.resolve(), root, model) as (host, child):
                exercise(host, child, project, model, first)


if __name__ == "__main__":
    main()
