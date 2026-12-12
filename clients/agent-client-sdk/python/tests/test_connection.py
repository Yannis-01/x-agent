import asyncio
import json
import os
import subprocess
import tempfile
import time
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

import httpx

from codeagent_sdk import connect
from codeagent_sdk.connection import _SharedAuth, _discover


def response(**kwargs):
    data = dict(
        protocol=1,
        instance_id="f" * 64,
        address="127.0.0.1:4444",
        token="b" * 64,
        expiry=int(time.time()) + 500,
    )
    data.update(kwargs)
    return subprocess.CompletedProcess([], 0, json.dumps(data).encode())


class ConnectionTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.binary = self.root / "fixture"
        self.binary.touch()
        self.options = dict(
            app_id="app", api_key="key", config_dir=self.root, binary_path=self.binary
        )

    def test_sync_close_requires_async_pool_to_be_closed_first(self):
        from codeagent_sdk.connection import Connection
        async def exercise():
            client, child = Mock(), Mock()
            client._async_client = httpx.AsyncClient(trust_env=False)
            connection = Connection(client, child)
            with self.assertRaisesRegex(RuntimeError, "aclose"):
                connection.close()
            child.close.assert_not_called()
            await connection.aclose()
            self.assertTrue(client._async_client.is_closed)
            child.close.assert_called_once()
        asyncio.run(exercise())

    @patch("codeagent_sdk.connection.subprocess.run")
    def test_default_shared_close_and_refresh_never_spawn_another_host(self, run):
        run.side_effect = [
            response(expiry=int(time.time()) + 4),
            response(token="c" * 64),
        ]

        def admit(request):
            self.assertEqual(request.headers["authorization"], "Bearer " + "c" * 64)
            return httpx.Response(
                200, json={"success": True, "negotiated_protocol": "v1.0"}
            )

        with patch.object(httpx.HTTPTransport, "handle_request", side_effect=admit):
            host = connect(**self.options)
            host.close()
        self.assertEqual(
            [call.args[0][1] for call in run.call_args_list],
            ["resident-connect", "resident-refresh"],
        )

    @patch("codeagent_sdk.connection.subprocess.run")
    def test_bad_grants_wrong_origin_and_new_instance_are_rejected(self, run):
        for item in (
            response(address="192.0.2.1:9000"),
            response(expiry=1),
            response(protocol=2),
        ):
            run.return_value = item
            with self.assertRaises(RuntimeError):
                _discover(self.binary, self.root, refresh=False)
        run.side_effect = [
            response(expiry=int(time.time()) + 4),
            response(instance_id="a" * 64),
        ]
        auth = _SharedAuth(self.binary, self.root)
        with self.assertRaisesRegex(RuntimeError, "origin"):
            auth._authorize(httpx.Request("GET", "http://127.0.0.1:4445/"))

        async def issue():
            async with httpx.AsyncClient(auth=auth, trust_env=False) as client:
                await client.get("http://127.0.0.1:4444/probe")

        with self.assertRaisesRegex(RuntimeError, "restarted"):
            asyncio.run(issue())

    @patch("codeagent_sdk.connection.subprocess.run")
    def test_explicit_app_admission_and_handshake_cannot_be_downgraded(self, run):
        run.return_value = response()
        for status in (401, 403, 426, 503):
            with patch.object(
                httpx.HTTPTransport,
                "handle_request",
                return_value=httpx.Response(status),
            ):
                with self.assertRaisesRegex(RuntimeError, "Incompatible"):
                    connect(**self.options)
        with patch.object(
            httpx.HTTPTransport,
            "handle_request",
            side_effect=[
                httpx.Response(200, json={"negotiated_protocol": "v1.0"}),
                httpx.Response(404),
            ],
        ):
            with self.assertRaisesRegex(ValueError, "404"):
                connect(**self.options)

    @patch("codeagent_sdk.connection._local_client")
    @patch("codeagent_sdk.connection.create_code_agent_server")
    def test_only_standalone_owns_child_and_keeps_private_state(self, start, create):
        for _ in range(2):
            start.return_value = Mock()
            app = connect(mode="standalone", **self.options)
            app.close()
            start.return_value.close.assert_called_once_with()
        self.assertEqual(len(list((self.root / "runs").glob("sdk-*"))), 2)

    @patch("codeagent_sdk.connection._binary", side_effect=AssertionError)
    def test_attach_never_discovers(self, _):
        with patch.object(
            httpx.HTTPTransport,
            "handle_request",
            return_value=httpx.Response(200, json={"success": True}),
        ):
            app = connect(
                mode="attach",
                app_id="app",
                api_key="key",
                base_url="http://127.0.0.1:9000",
                token="fixture",
            )
            app.close()
        with self.assertRaises(ValueError):
            connect(mode="attach", **self.options)

    @unittest.skipUnless(
        os.environ.get("CODEAGENT_SDK_TEST_BINARY"), "set CODEAGENT_SDK_TEST_BINARY"
    )
    def test_real_clients_and_private_run(self):
        binary = os.environ["CODEAGENT_SDK_TEST_BINARY"]
        options = dict(
            app_id="test.codeagent.sdk",
            config_dir=self.root,
            directory=str(self.root),
            binary_path=binary,
        )
        try:
            first = connect(**options)
            self.addCleanup(first.close)
            second = connect(**options)
            self.addCleanup(second.close)
            self.assertEqual(first.client.base_url, second.client.base_url)
            first.close()
            self.assertTrue(
                second.client.get_httpx_client().get("global/health").json()["healthy"]
            )
            private = connect(mode="standalone", **options)
            try:
                self.assertNotEqual(private.client.base_url, second.client.base_url)
                self.assertTrue(
                    private.client.get_httpx_client()
                    .get("global/health")
                    .json()["healthy"]
                )
            finally:
                private.close()
            self.assertEqual(len(list((self.root / "runs").glob("sdk-*"))), 1)
            self.assertTrue(
                second.client.get_httpx_client().get("global/health").json()["healthy"]
            )
        finally:
            subprocess.run(
                [binary, "resident-stop", "--data-dir", str(self.root)],
                timeout=45,
                check=True,
                stdout=subprocess.DEVNULL,
            )
