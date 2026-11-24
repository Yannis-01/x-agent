import assert from "node:assert/strict";
import test from "node:test";
import { ApiClient } from "../api.mjs";

export const capsule = {
    approval_id: `approval-turn-${"d".repeat(32)}`,
    session_id: "session/local", turn_id: "turn-2", turn_state_version: 7,
    expires_at: 2_000_000_000, plugin_id: "worker.note", plugin_version: "1.0.0",
    capability: "executor.save_note", action: "save_note", risk: "high",
    permissions: ["filesystem.artifacts"], parameter_digest: "e".repeat(64),
};

const json = (data, status = 200) => new Response(JSON.stringify(data), { status });

test("运行时审批读取会话绑定的安全字段并沿用同源 CSRF 写入", async () => {
    const abort = new AbortController();
    const token = "a".repeat(64);
    const proof = "b".repeat(64);
    const command = { request_id: "decision-request", idempotency_key: "decision-key" };
    const api = await ApiClient.redeem("device", token, undefined, async (path, init) => {
        if (path.endsWith("browser/redeem")) return json({ token, csrf_token: proof, expires_at: capsule.expires_at });
        assert.equal(init.headers.get("authorization"), `Bearer ${token}`);
        assert.equal(init.mode, "same-origin");
        assert.equal(init.redirect, "error");
        assert.equal(init.signal, abort.signal);
        if (init.method === "GET") {
            assert.equal(path, "/api/v1/sessions/session%2Flocal/approval");
            assert.equal(init.headers.get("x-codeagent-csrf"), null);
            return json({ ...capsule, parameters: { raw: "mock-secret" }, token: "ignored" });
        }
        assert.equal(path, `/api/v1/approvals/${capsule.approval_id}/respond`);
        assert.equal(init.headers.get("x-codeagent-csrf"), proof);
        assert.deepEqual(JSON.parse(init.body), {
            ...command, approval_id: capsule.approval_id, turn_state_version: 7, decision: "denied",
        });
        return json({ approval_id: capsule.approval_id, state: "resolved" }, 202);
    });
    const pending = await api.pendingApproval(capsule.session_id, abort.signal);
    assert.deepEqual(pending, capsule);
    assert.deepEqual(await api.respondApproval(pending, "denied", command, abort.signal), {
        approval_id: capsule.approval_id, state: "resolved",
    });
});

test("审批读取拒绝不同会话或不完整摘要，提交拒绝非运行时审批或错误回执", async () => {
    const noFetch = new ApiClient("secret", () => assert.fail("invalid requests must not be sent"));
    const command = { request_id: "request", idempotency_key: "key" };
    await assert.rejects(noFetch.pendingApproval(".."), /会话标识/);
    await assert.rejects(noFetch.respondApproval({ ...capsule, approval_id: "approval-http-01" }, "approved", command), /无效/);
    await assert.rejects(noFetch.respondApproval(capsule, "unknown", command), /无效/);
    for (const change of [{ session_id: "other" }, { turn_state_version: Infinity }, { parameter_digest: "short" }, { risk: "untrusted" }]) {
        const api = new ApiClient("secret", async () => json({ ...capsule, ...change }));
        await assert.rejects(api.pendingApproval(capsule.session_id), /无效的审批摘要/);
    }
    const mismatched = new ApiClient("secret", async () => json({ approval_id: "other", state: "resolved" }, 202));
    await assert.rejects(mismatched.respondApproval(capsule, "cancelled", command), /无效的审批回执/);
    const empty = new ApiClient("secret", async () => json(null));
    assert.equal(await empty.pendingApproval(capsule.session_id), null);
});
