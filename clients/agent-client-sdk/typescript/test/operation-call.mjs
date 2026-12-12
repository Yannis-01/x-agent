import assert from "node:assert/strict";
import test from "node:test";
import { createCodeAgentClient } from "../dist/v2/index.js";

test("operation ID calls encode each combination of path, query and JSON body", async () => {
  for (let mask = 0; mask < 8; mask++) {
    const args = {};
    if (mask & 1) args.path = { project: "a/b", id: 42 };
    if (mask & 2) args.query = { filter: { active: true }, tag: ["a", "b"] };
    if (mask & 4) args.body = null;
    const client = await createCodeAgentClient({
      baseUrl: "http://localhost", appId: "test", apiKey: "test",
      responseValidator: value => assert.equal(value.result, true),
      responseTransformer: value => value.result,
      fetch: async request => {
        const url = new URL(request.url);
        if (url.pathname.endsWith("/auth/validate")) return Response.json({ success:true });
        if (url.pathname.endsWith("/sdk/operations/tickets.test"))
          return Response.json(["POST", mask & 1 ? "/tickets/{project}/{id}" : "/tickets"]);
        assert.equal(request.headers.get("x-codeagent-operation-id"), "tickets.test");
        assert.equal(url.pathname, "/api/v2/tickets" + (mask & 1 ? "/a%2Fb/42" : ""));
        assert.deepEqual([...url.searchParams], mask & 2 ? [["filter[active]", "true"], ["tag", "a"], ["tag", "b"]] : []);
        assert.equal(await request.text(), mask & 4 ? "null" : "");
        return Response.json({result: true});
      }
    });
    assert.equal(await client.call("tickets.test",args),true);
  }
});
