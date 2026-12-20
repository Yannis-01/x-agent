"""Verify model codes through the existing session.error event with a real Core process."""

import asyncio
from contextlib import aclosing
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import socket
import struct
import tempfile
import threading
import time
import unittest

import httpx
import codeagent_sdk as sdk
from codeagent_sdk.client import AuthenticatedClient
from codeagent_sdk.v2.api.event import event_subscribe


class Gateway(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def respond(self, data, status=200, kind="application/json"):
        self.send_response(status)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        self.respond(
            b'{"object":"list","data":[{"id":"fixture-model","object":"model","owned_by":"lab"}]}'
        )

    def do_POST(self):
        self.rfile.read(int(self.headers.get("Content-Length", "0")))
        mode = self.server.mode
        self.server.calls.append(mode)
        if mode == "bare":
            self.respond(b"", 413)
            return
        if mode == "large":
            self.respond(
                b'{"error":{"code":"request_too_large","message":"private-sentinel"}}',
                413,
            )
            return
        prefix = b'data: {"choices":[{"index":0,"delta":{"content":"OK"},"finish_reason":null}]}\n\n'
        responses = self.path.rstrip("/").endswith("/responses")
        if responses:
            prefix = b'data: {"type":"response.output_text.delta","output_index":0,"content_index":0,"item_id":"msg_1","delta":"OK"}\n\n'
        if mode in ("explicit", "middle"):
            failure = {"error": {"code": "quota_exceeded", "message": "private-sentinel"}}
            if responses:
                failure = {"type": "response.failed", "response": {"status": "failed", **failure}}
            payload = b"data: " + json.dumps(failure).encode() + b"\n\n"
            self.respond((prefix if mode == "middle" else b"") + payload, kind="text/event-stream")
            return
        if mode == "reset":
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(prefix) + 256))
            self.end_headers()
            self.wfile.write(prefix)
            self.wfile.flush()
            # Let Core consume the first delta before aborting the socket.
            time.sleep(0.2)
            linger = struct.pack("HH" if os.name == "nt" else "ii", 1, 0)
            self.connection.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, linger)
            self.close_connection = True
            self.connection.close()
            return
        if mode == "ok":
            prefix += (
                b'data: {"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}\n\n'
                b'data: {"choices":[],"usage":{"prompt_tokens":3,"completion_tokens":1,"total_tokens":4}}\n\n'
                b"data: [DONE]\n\n"
            )
        self.respond(prefix, kind="text/event-stream")


async def matching(events, session_id, expected):
    async for frame in events:
        data = frame.data
        if (
            data.get("type") == expected
            and data["properties"].get("sessionID") == session_id
        ):
            return frame
    raise AssertionError("event stream ended before terminal event")


@unittest.skipUnless(
    os.environ.get("CODEAGENT_BINARY_PATH"), "requires Core executable"
)
class ModelErrorProjection(unittest.TestCase):
    def test_chat_model_error_codes(self):
        self.live_faults("openai-chat")

    def test_responses_model_error_codes(self):
        self.live_faults("openai-responses")

    def live_faults(self, protocol):
        with (
            tempfile.TemporaryDirectory() as folder,
            ThreadingHTTPServer(("127.0.0.1", 0), Gateway) as gw,
        ):
            workspace = Path(folder).resolve() / "workspace"
            workspace.mkdir()
            config = Path(folder).resolve() / "config"
            config.mkdir()
            settings = {
                "enterprise": {
                    "providers": {
                        "lab": {
                            "protocol": protocol,
                            "apiBaseUrl": f"http://127.0.0.1:{gw.server_port}/v1",
                            "apiKey": "fixture",
                            "mainModel": "fixture-model",
                        }
                    }
                }
            }
            (config / "settings.json").write_text(json.dumps(settings), encoding="utf8")
            gw.calls = []
            gw.mode = "ok"
            thread = threading.Thread(target=gw.serve_forever, daemon=True)
            thread.start()
            try:
                server = sdk.create_code_agent_server(
                    cwd=workspace,
                    config_dir=config,
                    timeout=45,
                    env={
                        "CODEAGENT3_CONFIG_DIR": str(config),
                        "CODEAGENT3_SETTINGS_DIR": str(config),
                        "CODEAGENT_ALLOW_INSECURE_MODEL_HTTP": "1",
                    },
                )
                try:
                    failures = asyncio.run(
                        asyncio.wait_for(
                            self.run_faults(server, str(workspace), gw, protocol), 90
                        )
                    )
                finally:
                    server.close()
                self.check_call_logs(Path(folder), failures)
            finally:
                gw.shutdown()
                thread.join(timeout=5)

    def check_call_logs(self, folder, failures):
        # Each fixture uses a distinct session, with one turn per run.
        seen = set()
        for path in folder.rglob("model-management.log*"):
            payload = path.read_text(encoding="utf8")
            self.assertNotIn("private-sentinel", payload)
            for line in payload.splitlines():
                fields = json.loads(line)["fields"]
                if fields.get("message") != "model_api_call" or fields.get("outcome") != "failed":
                    continue
                run = fields["run_id"]
                self.assertNotIn(run, seen)
                seen.add(run)
                code = failures[run]
                self.assertEqual(fields["error_detail"], code)
                self.assertTrue(fields["request_id"])
                self.assertEqual(fields["attempt"], 1)
                self.assertEqual(fields["http_status"], 413 if code == "request_payload_too_large" else 200)
                if code in {"connection_reset", "missing_sse_terminal"}:
                    self.assertEqual(fields["cause"], code)
                    stage = "response_body" if code == "connection_reset" else "decode"
                    self.assertEqual(fields["failure_stage"], stage)
                    self.assertEqual(fields["mapped_status"], 502)
        self.assertEqual(seen, set(failures))

    async def run_faults(self, server, workspace, gateway, protocol):
        failures = {}
        url = server.url + "/api/v2"
        headers = {"x-app-id": "test.codeagent.sdk"}
        client = AuthenticatedClient(base_url=url, token=server.token, headers=headers)
        async with (
            client,
            httpx.AsyncClient(
                headers={**headers, "Authorization": "Bearer " + server.token},
                params={"directory": workspace},
                trust_env=False,
                timeout=60,
            ) as http,
            aclosing(
                event_subscribe.async_stream(client=client, directory=workspace)
            ) as events,
        ):
            self.assertEqual((await anext(events)).event, "server.connected")
            for mode, code in (
                ("ok", None),
                ("explicit", "quota_exhausted"),
                ("middle", "quota_exhausted"),
                ("clean", "missing_sse_terminal"),
                ("reset", "connection_reset"),
                ("large", "request_payload_too_large"),
                ("bare", "request_payload_too_large"),
            ):
                if mode == "ok" and protocol == "openai-responses":
                    continue
                gateway.mode = mode
                count = len(gateway.calls)
                session = await http.post(url + "/session", json={"title": "test"})
                session.raise_for_status()
                sid = session.json()["id"]
                reply = await http.post(
                    f"{url}/session/{sid}/prompt_async",
                    json={
                        "parts": [{"type": "text", "text": "test"}],
                        "model": {"providerID": "lab", "modelID": "fixture-model"},
                    },
                )
                self.assertEqual(reply.status_code, 202)
                expected = "session.completed" if mode == "ok" else "session.error"
                event = (await matching(events, sid, expected)).data
                self.assertTrue(event["id"])
                self.assertEqual(gateway.calls[count:], [mode])
                if code is None:
                    continue
                props = event["properties"]
                self.assertTrue(props["final"])
                error = props["error"]
                self.assertEqual(error["name"], "UnknownError")
                self.assertEqual(error["error_code"], "ModelRequest:HandlerFailed")
                self.assertEqual(error["data"]["message"], code)
                self.assertTrue(error["data"]["ref"])
                self.assertEqual(set(error["data"]), {"message", "ref"})
                self.assertNotIn("private-sentinel", json.dumps(event))
                run = error["data"]["ref"].rsplit("/", 1)[0]
                self.assertNotIn(run, failures)
                failures[run] = code
        return failures
