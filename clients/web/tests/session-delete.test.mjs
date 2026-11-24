import test from "node:test";
import assert from "node:assert/strict";
import { ApiClient } from "../api.mjs";

test("删除预览与确认使用同一个会话版本和幂等命令", async () => {
    const command = { request_id: "request", idempotency_key: "key" };
    const token = "a1".repeat(32);
    const seen = [];
    const api = new ApiClient("test-bearer", async (url, options) => {
        assert.equal(url, "/api/v1/sessions/demo/delete");
        const body = JSON.parse(options.body);
        seen.push(body);
        const response = body.confirmation_token
            ? {session_id: "demo", state: "Deleted", state_version: 3}
            : {session_id: "demo", state: "confirmation_required", state_version: 2,
                confirmation_token: token, expires_at_unix_seconds: 2_000_000_000};
        return Response.json(response, {status: 202});
    });
    const preview = await api.sessionDeletion("demo", 2, command);
    const receipt = await api.sessionDeletion("demo", 2, command, preview.confirmation_token);
    assert.equal(receipt.state, "Deleted");
    assert.deepEqual(seen, [
        {...command, state_version: 2},
        {...command, state_version: 2, confirmation_token: token},
    ]);
});
