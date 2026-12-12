import unittest

import httpx

from codeagent_sdk.client import Client


class OperationTests(unittest.IsolatedAsyncioTestCase):
    async def test_all_input_combinations(self):
        for mask in range(8):
            args = {}
            if mask & 1:
                args["path"] = {"project": "a/b", "id": 42}
            if mask & 2:
                args["query"] = {"filter": {"active": True}, "tag": ["a", "b"]}
            if mask & 4:
                args["body"] = None

            def respond(request):
                if request.url.path == "/api/v2/sdk/operations/tickets.test":
                    template = "/tickets/{project}/{id}" if mask & 1 else "/tickets"
                    return httpx.Response(200, json=["POST", template])
                self.assertEqual(request.headers["x-codeagent-operation-id"], "tickets.test")
                expected = b"/api/v2/tickets"
                if mask & 1:
                    expected += b"/a%2Fb/42"
                if mask & 2:
                    expected += b"?filter%5Bactive%5D=true&tag=a&tag=b"
                self.assertEqual(request.url.raw_path, expected)
                self.assertEqual(request.content, b"null" if mask & 4 else b"")
                return httpx.Response(200, json=True)

            client = Client(
                base_url="http://core/api/v2",
                httpx_args={"transport": httpx.MockTransport(respond)},
            )
            with client:
                self.assertTrue(client.call("tickets.test", **args))
            async with client:
                self.assertTrue(await client.call_async("tickets.test", **args))
