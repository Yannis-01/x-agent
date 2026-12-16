"""SP-40: paired handoff with actual queue admission, model dispatch and late approval."""
import argparse
import tempfile
from pathlib import Path

from check_shared_execution import Model, Session, eventually, fixture, require


def exercise(host, project, model):
    source = Session(host, project, "project")
    query = source.query
    host.request("/api/v2/web/start" + query, {})
    device, nonce = host.command("host", "web-code").decode().strip().split("|")
    web = {"Origin": "http://" + host.address}
    credentials = host.request("/api/v1/auth/browser/redeem", {"device_id": device, "nonce": nonce},
                               auth=False, headers=web)
    web.update({"Authorization": "Bearer " + credentials["token"],
                "X-CodeAgent-CSRF": credentials["csrf_token"]})

    def create():
        return host.request("/api/v2/work-items" + query, {"source_session": source.sid, "title": "paired"})

    def transfer(item, actor):
        return host.request("/api/v2/work-items/" + item["id"] + "/takeover" + query,
                            {"revision": item["revision"], "session_id": item["session_id"]}, headers=actor)

    def headers(item, actor, key):
        return {**actor, "X-CodeAgent-Activation": item["activation"], "Idempotency-Key": key}

    def send(item, actor, key, text, expected=(202,)):
        return host.request("/api/v2/session/" + item["session_id"] + "/prompt_async" + query,
                            {"queued": True, "parts": [{"type": "text", "text": text}]},
                            headers=headers(item, actor, key), expect=expected)

    first = create()
    session = "/api/v2/session/" + first["session_id"]
    path = "/api/v2/work-items/" + first["id"]
    require(send(first, {}, "first", "input-held")["status"] == "started", "first dispatch failed")
    marker, release = model.take()
    require(marker == "input-held", "wrong first model request")
    replay = send(first, {}, "first", marker)
    require(replay.get("replayed"), "lost response was dispatched twice")
    send(first, {}, "first", "input-conflict", (409,))
    send(first, web, "stolen", "input-stolen", (403, 409))
    grant = transfer(first, web)
    require(grant["session_id"] == first["session_id"], "session identity changed")
    require(grant["execution"]["run"], "takeover did not report live execution")
    send(first, {}, "late", "input-stale", (403, 409))
    host.request(session + "/abort" + query, {}, headers=headers(first, {}, "old"), expect=(403, 409))
    cancel = headers(grant, web, "new")
    cancel["X-CodeAgent-Expected-Run"] = grant["execution"]["run"]
    require(host.request(session + "/abort" + query, {}, headers=cancel), "new holder could not abort")
    release.set()
    eventually(lambda: host.request(path + query)["execution"]["phase"] in ("finished", "cancelled"),
               "cancelled run did not settle")
    send(grant, web, "second", "input-next")
    marker, release = model.take()
    require(marker == "input-next", "old client dispatched a model request")
    release.set()
    eventually(lambda: host.request(path + query)["execution"]["phase"] == "finished",
               "new holder did not finish")
    history = host.request(session + "/message" + query)["data"]
    texts = [p["text"] for m in history for p in m["parts"] if p.get("type") == "text"]
    require(texts.count("reply-input-next") == 1, "duplicate or missing reply")
    require(model.seen == ["input-held", "input-next"], "unauthorized model call")
    print("PASS SP-40 live submission, replay, cross-device refusal, takeover, targeted abort and continuation", flush=True)

    before = create()
    send(before, {}, "tool", "input-tool")
    marker, release = model.take()
    require(marker == "input-tool", "wrong tool prompt")
    release.set()

    def pending():
        return next((row for row in host.request("/api/v2/permission" + query)
                     if row.get("sessionID") == before["session_id"]), None)

    row = eventually(pending, "missing pending approval")
    after = transfer(before, web)
    for version in ["v1", "v2"]:
        host.request("/api/" + version + "/permission/" + row["id"] + "/reply" + query, {"reply": "once"},
                     headers=headers(before, {}, "old"), expect=(403, 409))
    require(pending(), "stale approval changed the decision")
    host.request("/api/v2/permission/" + row["id"] + "/reply" + query, {"reply": "once"},
                 headers=headers(after, web, "new"), expect=(200, 409, 410))

    def settled():
        while not model.calls.empty():
            _, resume = model.take()
            resume.set()
        now = host.request("/api/v2/work-items/" + after["id"] + query)["execution"]
        return now["phase"] in ("finished", "cancelled")

    eventually(settled, "late approval did not settle")
    require(not list(host.root.rglob("sp-start")) and not list(host.root.rglob("sp-finish")),
            "old execution wrote a file after takeover")
    host.request("/api/v1/auth/logout", {}, headers=web, expect=(200, 204))
    send(after, web, "revoked", "input-revoked", (401, 403))
    require(transfer(after, {})["revision"] == after["revision"] + 1, "paired native device cannot reclaim")
    print("PASS SP-40 v1/v2 late approval fencing, zero leaked writes, revocation and fresh device takeover")


def run():
    parser = argparse.ArgumentParser()
    parser.add_argument("exe", type=Path)
    parser.add_argument("scratch", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(dir=args.scratch.resolve()) as scratch, Model() as model:
        model.tool_delay = 1
        root = Path(scratch)
        project = root / "project"
        project.mkdir()
        with fixture(args.exe.resolve(), root, model) as (host, _):
            exercise(host, project, model)


if __name__ == "__main__":
    run()
