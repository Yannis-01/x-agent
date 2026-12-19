import asyncio
from contextlib import aclosing
import importlib
from importlib import metadata
import json
import warnings
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

import httpx
import codeagent_sdk as sdk
from codeagent_sdk import v2
from codeagent_sdk.v2.api.event import event_subscribe
from codeagent_sdk.v2.api.global_ import global_health
from codeagent_sdk.v2.api.session import session_create
from codeagent_sdk.v2.models import SessionCreateRequest


class ChunkedEvents(httpx.SyncByteStream, httpx.AsyncByteStream):
    # One byte per read also splits UTF-8 characters, the BOM and CRLF.
    def __iter__(self):
        data = '\ufeffid: 1\rdata: {"s":"a\u2028b\u2029c"}\r\n\r\ndata: second\n\n'
        for byte in data.encode():
            yield bytes([byte])

    async def __aiter__(self):
        for chunk in self:
            yield chunk


class FactoryTests(unittest.TestCase):
    def test_missing_credentials_are_decided_by_server(self):
        for version, module in (("v1", sdk), ("v2", v2)):
            for credentials in (
                {},
                {"app_id": "", "api_key": ""},
                {"app_id": "app"},
                {"api_key": "key"},
            ):
                with self.subTest(version=version, credentials=credentials):
                    requests = []

                    def serve(request):
                        requests.append(request)
                        return httpx.Response(
                            200,
                            json={"success": len(requests) == 1, "message": "denied"},
                        )

                    options = {"transport": httpx.MockTransport(serve)}
                    with module.create_client(
                        "http://core", "token", **credentials, httpx_args=options
                    ):
                        pass
                    with self.assertRaisesRegex(ValueError, "denied"):
                        module.create_client(
                            "http://core", "token", **credentials, httpx_args=options
                        )
                    self.assertEqual(len(requests), 2)
                    for request in requests:
                        self.assertEqual(request.method, "POST")
                        self.assertEqual(
                            request.url.path, f"/api/{version}/auth/validate"
                        )
                        self.assertEqual(
                            request.headers.get("x-app-id"),
                            credentials.get("app_id") or None,
                        )
                        self.assertEqual(
                            request.headers["authorization"], "Bearer token"
                        )
                        self.assertEqual(
                            json.loads(request.content),
                            {
                                "appId": credentials.get("app_id", ""),
                                "apiKey": credentials.get("api_key", ""),
                            },
                        )

    def test_admission_timeout_at_public_entry_points(self):
        from codeagent_sdk.server import CodeAgentServer

        server = CodeAgentServer("http://core", "token", ".", None, "app", "key")
        seen = []

        def respond(pool, request, **kwargs):
            seen.append(request.extensions["timeout"]["read"])
            return httpx.Response(200, json={"success": True}, request=request)

        with patch.object(httpx.Client, "send", respond):
            for version, module in (("v1", sdk), ("v2", v2)):
                with server.client(version) as client:
                    self.assertIsNone(client.get_httpx_client().timeout.read)
                with module.create_client(
                    "http://core", "token", "app", "key", timeout=httpx.Timeout(8)
                ):
                    pass
                with server.client(version, admission_timeout=3):
                    pass
                with patch(
                    "codeagent_sdk.server.create_code_agent_server", return_value=server
                ) as launch:
                    app = sdk.create_code_agent(
                        version=version, timeout=60, admission_timeout=2
                    )
                    with app.client:
                        pass
                    self.assertEqual(launch.call_args.kwargs["timeout"], 60)
        self.assertEqual(seen, [5, 8, 3, 2] * 2)

    def test_admission_and_directory_for_both_versions(self):
        for module, version in [(sdk, "v1"), (v2, "v2")]:
            for success in [False, True]:
                requests = []

                def serve(req):
                    requests.append(req)
                    return httpx.Response(
                        200, json={"success": success, "message": "denied"}
                    )

                args = dict(
                    base_url=f"http://core/api/{version}/",
                    token="token",
                    app_id="app",
                    api_key="key",
                    directory="/bound",
                    httpx_args={"transport": httpx.MockTransport(serve)},
                )
                if not success:
                    with self.assertRaisesRegex(ValueError, "denied"):
                        module.create_client(**args)
                    continue
                with module.create_client(**args) as client:
                    http = client.get_httpx_client()
                    http.get("session")
                    http.get("session?directory=/explicit")
                    http.get("session?workspace=mine")
                    for header in ["x-codeagent-directory", "x-opencode-directory"]:
                        http.get("session", headers={header: "/elsewhere"})
                    self.assertEqual(
                        [r.url.params.get("directory") for r in requests],
                        ["/bound", "/bound", "/explicit", None, None, None],
                    )
                    self.assertEqual(
                        requests[0].url.path, f"/api/{version}/auth/validate"
                    )
                    self.assertEqual(
                        requests[0].headers["authorization"], "Bearer token"
                    )
                    self.assertEqual(requests[0].headers["x-app-id"], "app")
                    self.assertTrue(
                        requests[0].headers["user-agent"].startswith("codeagent-sdk/")
                    )
                    self.assertEqual(
                        requests[0].read(), b'{"appId":"app","apiKey":"key"}'
                    )

    def test_directory_follows_only_same_origin_redirects(self):
        seen = []
        targets = iter(
            [
                "https://core:443/next",
                "https://core:444/other",
                "https://cdn.example/file",
            ]
        )

        def serve(request):
            if request.url.path.endswith("validate"):
                return httpx.Response(200, json={"success": True})
            seen.append(request.url.params.get("directory"))
            target = next(targets, None)
            return (
                httpx.Response(302, headers={"Location": target})
                if target
                else httpx.Response(200)
            )

        with sdk.create_client(
            "https://core",
            "t",
            "a",
            "k",
            "/repo",
            follow_redirects=True,
            httpx_args={"transport": httpx.MockTransport(serve)},
        ) as client:
            client.get_httpx_client().get("asset").raise_for_status()
        self.assertEqual(seen, ["/repo", "/repo", None, None])

    def test_empty_sse_id_clears_default_on_reconnect(self):
        from codeagent_sdk.client import Client

        seen = []

        def serve(req):
            seen.append(req.headers.get("last-event-id"))
            return httpx.Response(200, text="id:\ndata: ok\n\n")

        with Client(
            base_url="https://core",
            headers={"Last-Event-ID": "initial"},
            httpx_args={"transport": httpx.MockTransport(serve)},
        ) as client:
            with patch("codeagent_sdk._sse.time.sleep"):
                list(event_subscribe.stream(client=client, max_retries=1))
            self.assertEqual(
                client.get_httpx_client().headers["last-event-id"], "initial"
            )
        self.assertEqual(seen, ["initial", None])

    def test_chunked_unicode_sse(self):
        from codeagent_sdk.client import Client

        transport = httpx.MockTransport(
            lambda req: httpx.Response(200, stream=ChunkedEvents())
        )
        with Client(
            base_url="http://core", httpx_args={"transport": transport}
        ) as client:
            frames = list(event_subscribe.stream(client=client, max_retries=0))
        self.assertEqual(
            [(f.id, f.data) for f in frames],
            [("1", {"s": "a\u2028b\u2029c"}), ("1", "second")],
        )

    def test_with_headers_overrides_case_insensitively(self):
        def serve(req):
            return httpx.Response(
                200,
                json={"success": True, "received": req.headers.get_list("x-app-id")},
            )

        with sdk.create_client(
            "http://core",
            "t",
            "original",
            "k",
            httpx_args={"transport": httpx.MockTransport(serve)},
        ) as client:
            with client.with_headers({"X-App-Id": "override"}) as clone:
                self.assertEqual(
                    clone.get_httpx_client().get("probe").json()["received"],
                    ["override"],
                )
            self.assertEqual(
                client.get_httpx_client().get("probe").json()["received"], ["original"]
            )

    def test_replacing_sync_client_releases_only_sdk_owned_pool(self):
        transport = httpx.MockTransport(
            lambda req: httpx.Response(200, json={"success": True})
        )
        with (
            httpx.Client() as external,
            sdk.create_client(
                "http://core", "t", "a", "k", httpx_args={"transport": transport}
            ) as client,
        ):
            admission = client.get_httpx_client()
            client.set_httpx_client(admission)
            self.assertFalse(admission.is_closed)
            client.set_httpx_client(external)
            self.assertTrue(admission.is_closed)
            replacement = httpx.Client()
            client.set_httpx_client(replacement)
            self.assertFalse(external.is_closed)
        self.assertTrue(replacement.is_closed)

    def test_missing_admission_route_is_rejected(self):
        transport = httpx.MockTransport(
            lambda req: httpx.Response(
                404, json={"error": {"error_code": "server.route_not_found"}}
            )
        )
        for factory in (sdk.create_client, v2.create_client):
            with self.assertRaisesRegex(ValueError, "HTTP 404"):
                factory(
                    "http://core", "t", "a", "k", httpx_args={"transport": transport}
                )

    def test_sse_reconnect_and_resume(self):
        requests = []

        def serve(req):
            requests.append(req)
            if req.url.path.endswith("validate"):
                return httpx.Response(200, json={"success": True})
            if len(requests) == 3:
                return httpx.Response(204)
            return httpx.Response(
                200, text='id: 会话-1\nevent: custom\ndata: {"ok":true}\n\n'
            )

        with v2.create_client(
            "http://core",
            "t",
            "a",
            "k",
            httpx_args={"transport": httpx.MockTransport(serve)},
        ) as client:
            with patch("codeagent_sdk._sse.time.sleep") as sleep:
                frames = list(event_subscribe.stream(client=client, max_retries=2))
            self.assertEqual([call.args[0] for call in sleep.call_args_list], [3, 6])
            self.assertEqual(
                (frames[0].event, frames[0].data), ("custom", {"ok": True})
            )
            self.assertEqual(frames[0].id, "会话-1")
            self.assertIn(
                (b"Last-Event-ID", "会话-1".encode()), requests[-1].headers.raw
            )
            self.assertEqual(len(frames), 2)

    def test_retry_directive_cursor_and_exhaustion(self):
        requests = []

        def serve(req):
            requests.append(req)
            if req.url.path.endswith("validate"):
                return httpx.Response(200, json={"success": True})
            if len(requests) == 2:
                return httpx.Response(200, text="retry: 100\nid: cursor\n\n")
            return httpx.Response(503)

        with v2.create_client(
            "http://core",
            "t",
            "a",
            "k",
            httpx_args={"transport": httpx.MockTransport(serve)},
        ) as client:
            with patch("codeagent_sdk._sse.time.sleep") as sleep:
                self.assertEqual(
                    list(event_subscribe.stream(client=client, max_retries=2)), []
                )
            self.assertEqual([c.args[0] for c in sleep.call_args_list], [0.1, 0.2])
            self.assertEqual(requests[-1].headers["last-event-id"], "cursor")

    def test_sse_modules_expose_only_streaming_operations(self):
        for prefix in ("codeagent_sdk", "codeagent_sdk.v2"):
            for route in ("event.event_subscribe", "global_.global_event"):
                endpoint = importlib.import_module(f"{prefix}.api.{route}")
                self.assertTrue(callable(endpoint.stream))
                self.assertTrue(callable(endpoint.async_stream))
                for name in ("sync", "sync_detailed", "asyncio", "asyncio_detailed"):
                    self.assertFalse(hasattr(endpoint, name), f"{route}.{name}")

    def test_session_status_names_represent_their_schemas(self):
        from typing import get_args

        for prefix in ("codeagent_sdk", "codeagent_sdk.v2"):
            models = importlib.import_module(prefix + ".models")
            variants = get_args(models.SessionStatus)
            self.assertEqual(len(variants), 4)
            value = models.SessionStatusType0.from_dict({"type": "idle"})
            self.assertIsInstance(value, models.SessionStatus)
            self.assertEqual(value.to_dict(), {"type": "idle"})
            self.assertEqual(
                set(get_args(models.SessionLifecycleStatus)),
                {"busy", "idle", "requires_action"},
            )

    def test_unexpected_status_and_generated_types(self):
        for prefix in ("codeagent_sdk", "codeagent_sdk.v2"):
            types = importlib.import_module(prefix + ".types")
            self.assertFalse(types.UNSET)
            from typing import get_args

            models = importlib.import_module(prefix + ".models")
            self.assertIn(models.EventSessionCreated, get_args(models.Event))
            self.assertIn(models.AssistantMessage, get_args(models.Message))
            get_health = importlib.import_module(prefix + ".api.global_.global_health")
            cls = importlib.import_module(prefix + ".client").AuthenticatedClient
            exc = importlib.import_module(prefix + ".errors").UnexpectedStatus
            http = httpx.Client(
                base_url="http://core",
                transport=httpx.MockTransport(lambda req: httpx.Response(418)),
            )
            with cls(
                base_url="http://core", token="t", raise_on_unexpected_status=True
            ).set_httpx_client(http) as client:
                with self.assertRaises(exc):
                    get_health.sync(client=client)


class AsyncTests(unittest.IsolatedAsyncioTestCase):
    async def test_sse_commits_cursor_only_at_block_boundary(self):
        from codeagent_sdk.client import Client

        for asynchronous in (False, True):
            seen = []

            def serve(req):
                seen.append(req.headers.get("last-event-id"))
                data = [
                    "id: 1\ndata: first\n\nid: 2\ndata: interrupted\n",
                    "id: 2\ndata: replayed\n\nid: checkpoint\n\n",
                    "",
                ][len(seen) - 1]
                return httpx.Response(200, text=data)

            client = Client(
                base_url="http://core",
                httpx_args={"transport": httpx.MockTransport(serve)},
            )
            if asynchronous:
                async with client:
                    with patch("codeagent_sdk._sse.asyncio.sleep"):
                        frames = [
                            f
                            async for f in event_subscribe.async_stream(
                                client=client, max_retries=2
                            )
                        ]
            else:
                with client, patch("codeagent_sdk._sse.time.sleep"):
                    frames = list(event_subscribe.stream(client=client, max_retries=2))
            self.assertEqual(
                [(f.id, f.data) for f in frames], [("1", "first"), ("2", "replayed")]
            )
            self.assertEqual(seen, [None, "1", "checkpoint"])

    async def test_sse_retries_proxy_failure(self):
        from codeagent_sdk.client import Client

        for asynchronous in (False, True):
            attempts = []

            def serve(request, attempts=attempts):
                attempts.append(request)
                if len(attempts) == 1:
                    raise httpx.ProxyError("temporary proxy failure")
                return httpx.Response(200, text="data: recovered\n\n")

            client = Client(
                base_url="http://core",
                httpx_args={"transport": httpx.MockTransport(serve)},
            )
            if asynchronous:
                async with client:
                    with patch("codeagent_sdk._sse.asyncio.sleep"):
                        frames = [
                            f
                            async for f in event_subscribe.async_stream(
                                client=client, max_retries=1
                            )
                        ]
            else:
                with client, patch("codeagent_sdk._sse.time.sleep"):
                    frames = list(event_subscribe.stream(client=client, max_retries=1))
            self.assertEqual([frame.data for frame in frames], ["recovered"])
            self.assertEqual(len(attempts), 2)

    async def test_replacing_pool_with_pending_close(self):
        from codeagent_sdk.client import Client

        with httpx.Client() as replacement:
            async with Client(base_url="http://core") as client:
                pool = httpx.Client()
                client.set_httpx_client(pool)
                with client:
                    pass
                client.set_httpx_client(pool)
                self.assertFalse(pool.is_closed)
                client.set_httpx_client(replacement)
                self.assertTrue(pool.is_closed)
            self.assertFalse(replacement.is_closed)

    async def test_permanent_sse_errors_propagate_without_retry(self):
        from codeagent_sdk.client import Client

        for code in (401, 403, 404):
            for asynchronous in (False, True):
                transport = httpx.MockTransport(lambda req: httpx.Response(code))
                client = Client(
                    base_url="http://core", httpx_args={"transport": transport}
                )
                with self.assertRaises(httpx.HTTPStatusError) as error:
                    if asynchronous:
                        async with client:
                            with patch(
                                "codeagent_sdk._sse.asyncio.sleep",
                                side_effect=AssertionError("unexpected retry"),
                            ):
                                await anext(event_subscribe.async_stream(client=client))
                    else:
                        with (
                            client,
                            patch(
                                "codeagent_sdk._sse.time.sleep",
                                side_effect=AssertionError("unexpected retry"),
                            ),
                        ):
                            next(event_subscribe.stream(client=client))
                self.assertEqual(error.exception.response.status_code, code)

    async def test_outer_async_scope_keeps_inner_sync_pool(self):
        from codeagent_sdk.client import Client

        transport = httpx.MockTransport(lambda req: httpx.Response(200))
        for injected in (False, True):
            client = Client(base_url="http://core", httpx_args={"transport": transport})
            if injected:
                client.set_httpx_client(
                    httpx.Client(base_url="http://core", transport=transport)
                )
            async with client:
                with client:
                    pool = client.get_httpx_client()
                self.assertEqual(pool.get("probe").status_code, 200)
            self.assertTrue(pool.is_closed)

    async def test_path_parameters_remain_one_segment(self):
        from http import HTTPStatus
        from codeagent_sdk.client import AuthenticatedClient

        paths = []

        def serve(request):
            paths.append(request.url.raw_path)
            return httpx.Response(404)

        for prefix in ("codeagent_sdk", "codeagent_sdk.v2"):
            connect = importlib.import_module(prefix + ".api.mcp.mcp_connect")
            client = AuthenticatedClient(
                base_url="http://core",
                token="t",
                httpx_args={"transport": httpx.MockTransport(serve)},
            )
            with client:
                async with client:
                    for name, expected in (
                        ("team#1", b"team%231"),
                        ("a/b ?%雪", b"a%2Fb%20%3F%25%E9%9B%AA"),
                        ("..", b"%2E%2E"),
                    ):
                        with self.subTest(prefix=prefix, name=name):
                            sync = connect.sync_detailed(name, client=client)
                            asynchronous = await connect.asyncio_detailed(
                                name, client=client
                            )
                            self.assertIs(sync.status_code, HTTPStatus.NOT_FOUND)
                            self.assertIs(
                                asynchronous.status_code, HTTPStatus.NOT_FOUND
                            )
                            self.assertEqual(
                                paths[-2:], [b"/mcp/" + expected + b"/connect"] * 2
                            )

    async def test_nonstandard_http_status_preserves_response(self):
        from codeagent_sdk.client import AuthenticatedClient

        body = b"upstream timeout"
        for prefix in ("codeagent_sdk", "codeagent_sdk.v2"):
            health = importlib.import_module(prefix + ".api.global_.global_health")
            error = importlib.import_module(prefix + ".errors").UnexpectedStatus
            for strict in (False, True):
                with self.subTest(prefix=prefix, strict=strict):
                    client = AuthenticatedClient(
                        base_url="http://core",
                        token="t",
                        raise_on_unexpected_status=strict,
                        httpx_args={
                            "transport": httpx.MockTransport(
                                lambda req: httpx.Response(599, content=body)
                            )
                        },
                    )
                    with client:
                        async with client:
                            if strict:
                                with self.assertRaises(error) as sync:
                                    health.sync(client=client)
                                with self.assertRaises(error) as asynchronous:
                                    await health.asyncio(client=client)
                                for caught in (sync, asynchronous):
                                    self.assertEqual(
                                        (
                                            caught.exception.status_code,
                                            caught.exception.content,
                                        ),
                                        (599, body),
                                    )
                            else:
                                for response in (
                                    health.sync_detailed(client=client),
                                    await health.asyncio_detailed(client=client),
                                ):
                                    self.assertEqual(
                                        (
                                            response.status_code,
                                            response.content,
                                            response.parsed,
                                        ),
                                        (599, body, None),
                                    )

    async def test_sync_and_async_hooks_across_admission_and_requests(self):
        calls = []

        def sync_hook(value):
            calls.append(("sync", type(value).__name__))

        async def async_hook(value):
            await asyncio.sleep(0)
            calls.append(("async", type(value).__name__))

        hooks = {
            "request": [sync_hook, async_hook],
            "response": [async_hook, sync_hook],
        }
        transport = httpx.MockTransport(
            lambda req: httpx.Response(200, json={"success": True})
        )
        async with sdk.create_client(
            "https://core",
            "t",
            "a",
            "k",
            httpx_args={"transport": transport, "event_hooks": hooks},
        ) as client:
            await client.get_async_httpx_client().get("probe")
        self.assertEqual(
            calls,
            [
                ("sync", "Request"),
                ("sync", "Response"),
                ("sync", "Request"),
                ("async", "Request"),
                ("async", "Response"),
                ("sync", "Response"),
            ],
        )

    async def test_async_replacement_preserves_ownership_until_outer_exit(self):
        from codeagent_sdk.client import Client

        transport = httpx.MockTransport(lambda request: httpx.Response(200))
        async with httpx.AsyncClient() as external:
            async with Client(
                base_url="http://core", httpx_args={"transport": transport}
            ) as client:
                owned = client.get_async_httpx_client()
                await owned.get("/probe")
                async with client:
                    client.set_async_httpx_client(external)
                    replacement = httpx.AsyncClient()
                    client.set_async_httpx_client(replacement)
                self.assertFalse(owned.is_closed)
                self.assertFalse(replacement.is_closed)
            self.assertTrue(owned.is_closed)
            self.assertTrue(replacement.is_closed)
            self.assertFalse(external.is_closed)

    async def test_nested_async_scopes_preserve_pools_and_chunked_sse(self):
        def serve(req):
            if req.url.path.endswith("validate"):
                return httpx.Response(200, json={"success": True})
            return httpx.Response(200, stream=ChunkedEvents())

        client = v2.create_client(
            "http://core",
            "t",
            "a",
            "k",
            httpx_args={"transport": httpx.MockTransport(serve)},
        )
        admission = client.get_httpx_client()
        async with client:
            async with client:
                pool = client.get_async_httpx_client()
            self.assertFalse(admission.is_closed)
            frames = [
                frame
                async for frame in event_subscribe.async_stream(
                    client=client, max_retries=0
                )
            ]
            self.assertEqual(
                [f.data for f in frames], [{"s": "a\u2028b\u2029c"}, "second"]
            )
        self.assertTrue(pool.is_closed)
        self.assertTrue(admission.is_closed)

    async def test_async_empty_response_reconnects(self):
        from codeagent_sdk.v2.client import Client

        replies = iter(
            [httpx.Response(204), httpx.Response(200, text="data: resumed\n\n")]
        )
        transport = httpx.MockTransport(lambda req: next(replies))
        async with Client(
            base_url="http://core", httpx_args={"transport": transport}
        ) as client:
            with patch("codeagent_sdk._sse.asyncio.sleep") as sleep:
                frames = [
                    frame
                    async for frame in event_subscribe.async_stream(
                        client=client, max_retries=1
                    )
                ]
            sleep.assert_awaited_once_with(3)
            self.assertEqual([frame.data for frame in frames], ["resumed"])

    async def test_async_scope_closes_admission_pool(self):
        for factory in (sdk.create_client, v2.create_client):
            transport = httpx.MockTransport(
                lambda req: httpx.Response(200, json={"success": True})
            )
            client = factory(
                "http://core", "t", "a", "k", httpx_args={"transport": transport}
            )
            admission = client.get_httpx_client()
            async with client:
                asynchronous = client.get_async_httpx_client()
            self.assertTrue(asynchronous.is_closed)
            self.assertTrue(admission.is_closed)

    async def test_outer_sync_scope_keeps_its_pool(self):
        transport = httpx.MockTransport(
            lambda req: httpx.Response(200, json={"success": True})
        )
        with sdk.create_client(
            "http://core", "t", "a", "k", httpx_args={"transport": transport}
        ) as client:
            pool = client.get_httpx_client()
            async with client:
                pass
            self.assertEqual(pool.get("probe").status_code, 200)
        self.assertTrue(pool.is_closed)

    async def test_async_context_and_sse_frame(self):
        requests = []

        def serve(req):
            requests.append(req)
            if req.url.path.endswith("validate"):
                return httpx.Response(200, json={"success": True})
            return httpx.Response(
                200, text="event: server.connected\ndata: one\ndata: two\n\n"
            )

        with v2.create_client(
            "http://core",
            "t",
            "a",
            "k",
            "/repo",
            httpx_args={"transport": httpx.MockTransport(serve)},
        ) as client:
            async with client:
                async with aclosing(
                    event_subscribe.async_stream(client=client)
                ) as stream:
                    frame = await anext(stream)
                    self.assertEqual(
                        (frame.event, frame.data), ("server.connected", "one\ntwo")
                    )
                self.assertEqual(requests[-1].url.params["directory"], "/repo")


class LauncherTests(unittest.TestCase):
    def launch(self, root, program, **options):
        script = Path(root, "server.py")
        script.write_text(program)
        return sdk.create_code_agent_server(
            cwd=root,
            config_dir=root,
            binary_path=sys.executable,
            binary_args=[str(script)],
            **options,
        )

    def test_both_pipes_drain_and_close_reaps(self):
        program = """import json,sys,time
sys.stderr.write('x'*200000); sys.stderr.flush()
print('preparing')
print(json.dumps({'type':'codeagent.server.ready','base_url':'http://localhost','auth':{'token':'test'}}),flush=True)
sys.stdout.write('y'*200000+'\\n'); sys.stdout.flush()
time.sleep(60)
"""
        with tempfile.TemporaryDirectory() as root:
            server = self.launch(root, program)
            try:
                self.assertEqual(server.base_url, server.url)
                self.assertEqual(server.token, "test")
                self.assertIsNone(server.process.poll())
            finally:
                server.close()
                server.close()
            self.assertIsNotNone(server.process.poll())

    @unittest.skipUnless(os.name == "posix", "requires POSIX process groups")
    def test_group_cleanup_after_leader_exit_and_failed_handshake(self):
        import fcntl
        import time

        # The descendant holds a lock and inherits both output pipes.
        descendant = """import fcntl, pathlib, signal, time
lock = open("lock", "w")
fcntl.flock(lock, fcntl.LOCK_EX)
signal.signal(signal.SIGTERM, signal.SIG_IGN if pathlib.Path("ignore-term").exists() else signal.SIG_DFL)
pathlib.Path("locked").touch()
time.sleep(20)
"""
        for failure in (True, False):
            with tempfile.TemporaryDirectory() as root:
                if not failure:
                    Path(root, "ignore-term").touch()
                ready = (
                    '{"type":"codeagent.server.ready"}'
                    if failure
                    else '{"type":"codeagent.server.ready","base_url":"http://localhost","auth":{"token":"t"}}'
                )
                program = f"""import os, pathlib, subprocess, sys, time
assert os.getpgrp() == os.getpid()
subprocess.Popen([sys.executable, "-c", {descendant!r}])
while not pathlib.Path("locked").exists():
    time.sleep(.01)
print({ready!r}, flush=True)
"""
                if failure:
                    with self.assertRaisesRegex(ValueError, "missing"):
                        self.launch(root, program)
                else:
                    server = self.launch(root, program)
                    try:
                        server.process.wait(2)
                    finally:
                        server.close()
                    server.close()
                with Path(root, "lock").open() as lock:
                    deadline = time.monotonic() + 2
                    while True:
                        try:
                            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                            break
                        except BlockingIOError:
                            if time.monotonic() >= deadline:
                                self.fail("descendant retained lock after cleanup")
                            time.sleep(0.02)

    def test_relative_ca_survives_child_working_directory(self):
        program = """import json, os, time
from pathlib import Path
ca = Path(os.environ["NODE_EXTRA_CA_CERTS"])
assert ca.is_absolute() and ca.read_bytes() == b"fixture CA"
print(json.dumps({"type":"codeagent.server.ready","base_url":"http://localhost","auth":{"token":"test"}}),flush=True)
time.sleep(60)
"""
        with tempfile.TemporaryDirectory() as root:
            ca = Path(root, "ca.pem")
            ca.write_bytes(b"fixture CA")
            child = Path(root, "child")
            child.mkdir()
            server = self.launch(
                child, program, env={"NODE_EXTRA_CA_CERTS": os.path.relpath(ca)}
            )
            server.close()
            self.assertIsNotNone(server.process.poll())

    def test_binary_resolution_with_missing_sdk_metadata(self):
        from codeagent_sdk import server

        with (
            patch.object(server.sys, "platform", "linux"),
            patch.object(server.platform, "machine", return_value="x86_64"),
            patch.object(metadata, "distribution") as distribution,
            patch.object(
                metadata, "version", side_effect=metadata.PackageNotFoundError
            ),
            warnings.catch_warnings(record=True) as captured,
        ):
            distribution.return_value.locate_file.return_value = sys.executable
            self.assertEqual(server._binary(None, {}), Path(sys.executable).resolve())
            self.assertFalse(captured)

    def test_missing_binary_lists_remedies(self):
        with tempfile.TemporaryDirectory() as root:
            missing = Path(root, "missing-core")
            for options in (
                {"binary_path": missing},
                {"env": {"CODEAGENT_BINARY_PATH": str(missing)}},
            ):
                with (
                    self.subTest(options=options),
                    self.assertRaises(FileNotFoundError) as error,
                ):
                    sdk.create_code_agent_server(cwd=root, config_dir=root, **options)
                for detail in (
                    str(missing),
                    "CODEAGENT_BINARY_PATH",
                    "runtime wheel",
                    "codeagent_sdk/bin/codeagentcli",
                ):
                    self.assertIn(detail, str(error.exception))

    def test_invalid_timeout_rejected_before_spawn(self):
        with patch("codeagent_sdk.server.subprocess.Popen") as spawn:
            for timeout in (0, -1, float("inf"), float("nan")):
                with (
                    self.subTest(timeout=timeout),
                    self.assertRaisesRegex(ValueError, "finite and positive"),
                ):
                    sdk.create_code_agent_server(
                        cwd=".",
                        config_dir=".",
                        binary_path=sys.executable,
                        timeout=timeout,
                    )
            spawn.assert_not_called()

    def test_app_admission_over_http_and_failed_launch_cleanup(self):
        from codeagent_sdk import server

        program = """from http.server import BaseHTTPRequestHandler, HTTPServer
import json,sys
class Admission(BaseHTTPRequestHandler):
    def do_POST(self):
        credentials = json.loads(self.rfile.read(int(self.headers['content-length'])))
        if sys.argv[2] == 'empty':
            assert credentials == {'appId':'','apiKey':''}
            assert 'x-app-id' not in self.headers
        else:
            assert credentials == {'appId':'app','apiKey':'key'}
        assert self.path in ('/api/v1/auth/validate','/api/v2/auth/validate')
        self.send_response(int(sys.argv[1]))
        self.end_headers()
        self.wfile.write(b'{"success":true}')
host = HTTPServer(('127.0.0.1',0), Admission)
print(json.dumps({'type':'codeagent.server.ready','base_url':'http://127.0.0.1:%d' % host.server_port,'auth':{'token':'t'}}),flush=True)
host.serve_forever()
"""
        with tempfile.TemporaryDirectory() as root:
            script = Path(root, "core.py")
            script.write_text(program)
            options = dict(
                cwd=root,
                config_dir=root,
                binary_path=sys.executable,
            )
            for mode, credentials in (
                ("configured", {"app_id": "app", "api_key": "key"}),
                ("empty", {}),
            ):
                app = sdk.create_code_agent(
                    **options, **credentials, binary_args=[str(script), "200", mode]
                )
                try:
                    with app.client, app.server.client("v2"):
                        self.assertIsNone(app.server.process.poll())
                finally:
                    app.server.close()
            with patch.object(server, "_stop", wraps=server._stop) as stop:
                with self.assertRaisesRegex(ValueError, "HTTP 404"):
                    sdk.create_code_agent(
                        **options, binary_args=[str(script), "404", "empty"]
                    )
                self.assertIsNotNone(stop.call_args.args[0].poll())

    def test_failed_handshake(self):
        with tempfile.TemporaryDirectory() as root:
            with self.assertRaisesRegex(RuntimeError, "broken"):
                self.launch(root, 'import sys; print("broken",file=sys.stderr)')
            with self.assertRaisesRegex(ValueError, "missing"):
                self.launch(root, """print('{"type":"codeagent.server.ready"}')""")
            with self.assertRaisesRegex(TimeoutError, "timed out"):
                self.launch(root, "import time; time.sleep(60)", timeout=0.1)

    @unittest.skipUnless(
        os.environ.get("CODEAGENT_BINARY_PATH"), "requires Core executable"
    )
    def test_real_core_v1_v2_http_and_business_event(self):
        from codeagent_sdk.api.global_ import global_health as v1_health

        with tempfile.TemporaryDirectory() as root:
            repo = str(Path(root).resolve())
            # Exercise native HTTP and SSE independently of whether this Core
            # release provides the admission route tested above.
            from codeagent_sdk.client import AuthenticatedClient

            server = sdk.create_code_agent_server(cwd=repo, config_dir=repo)

            def native_client(version):
                return AuthenticatedClient(
                    base_url=f"{server.url}/api/{version}",
                    token=server.token,
                    headers={"x-app-id": "test.codeagent.sdk"},
                )

            try:
                with native_client("v1") as first, native_client("v2") as second:
                    self.assertTrue(v1_health.sync(client=first).healthy)
                    self.assertTrue(global_health.sync(client=second).healthy)

                    async def check():
                        async with (
                            second,
                            aclosing(
                                event_subscribe.async_stream(
                                    client=second, directory=repo
                                )
                            ) as frames,
                        ):
                            self.assertEqual(
                                (await anext(frames)).event, "server.connected"
                            )
                            session = await session_create.asyncio(
                                client=second,
                                directory=repo,
                                body=SessionCreateRequest(title="python-e2e"),
                            )
                            async for frame in frames:
                                if (
                                    frame.event == "session.created"
                                    and frame.data["properties"]["info"]["id"]
                                    == session.id
                                ):
                                    return
                            self.fail("event stream ended")

                    asyncio.run(asyncio.wait_for(check(), 15))
            finally:
                server.close()
            self.assertIsNotNone(server.process.poll())
