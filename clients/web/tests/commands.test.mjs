import assert from "node:assert/strict";
import test from "node:test";
import { ApiClient, ApiError } from "../api.mjs";
import { runCommand, retainTurnSubmission } from "../commands.mjs";

test("回执丢失后，旧拒绝和无关联冲突继续核对原提交", async () => {
    const sent = [];
    const replies = [
        () => { throw new TypeError("网络中断"); },
        () => Response.json({ code: "validation" }, { status: 400 }),
        () => Response.json({ code: "conflict", retryable: false }, { status: 409 }),
        () => Response.json({ code: "conflict", request_id: "other", retryable: false }, { status: 409 }),
        id => Response.json({ code: "conflict", request_id: id, retryable: true }, { status: 409 }),
        id => Response.json({ status: 409, code: "conflict", request_id: id, retryable: false }, { status: 400 }),
        () => Response.json({ code: "permission_denied", retryable: false }, { status: 403 }),
        () => Response.json({ turn_id: "turn-123" }, { status: 202 }),
        () => Response.json({ turn_id: "turn-124" }, { status: 202 }),
    ];
    const api = new ApiClient("local", async (path, options) => {
        assert.equal(path, "/api/v1/sessions/s/turns");
        const body = JSON.parse(options.body);
        sent.push(body);
        return replies.shift()(body.request_id);
    });
    const commands = new Map();
    const submit = () => runCommand(commands, ["submit", null, "输入"],
        id => api.submitTurn("s", "输入", id), retainTurnSubmission);
    for (let i = 0; i < 7; i++) await assert.rejects(submit());
    assert.deepEqual(await submit(), { turn_id: "turn-123" });
    assert.ok(sent.slice(0, 8).every(body => body.request_id === sent[0].request_id
        && body.idempotency_key === sent[0].idempotency_key));
    assert.deepEqual(await submit(), { turn_id: "turn-124" });
    assert.notEqual(sent[8].request_id, sent[0].request_id);
    assert.notEqual(sent[8].idempotency_key, sent[0].idempotency_key);
});

test("promptAsync 只发送 prompt 与 request_id，回执按 submission_id 使用", async () => {
    const sent = [];
    const receipt = { session_id: "s", submission_id: "submission-1", instance_id: "instance-1",
        state: "started", run_id: "run-1" };
    const api = new ApiClient("local", async (path, options) => {
        sent.push([path, JSON.parse(options.body)]);
        return Response.json(receipt, { status: 202 });
    });
    const result = await api.submitPrompt("s", "输入", { request_id: "request-1", idempotency_key: "unused" });
    assert.deepEqual(result, receipt);
    assert.deepEqual(sent, [["/api/v1/sessions/s/promptAsync", { prompt: "输入", request_id: "request-1" }]]);
});

test("已回显原请求的明确键冲突释放原标识，下次提交使用新键", async () => {
    const sent = [];
    const api = new ApiClient("local", async (_, options) => {
        const body = JSON.parse(options.body);
        sent.push(body);
        if (sent.length === 1) throw new TypeError("网络中断");
        if (sent.length === 2) return Response.json({ code: "conflict", request_id: body.request_id,
            retryable: false }, { status: 409 });
        return Response.json({ turn_id: "turn-123" }, { status: 202 });
    });
    const commands = new Map();
    const submit = () => runCommand(commands, ["submit", null, "输入"],
        id => api.submitTurn("s", "输入", id), retainTurnSubmission);
    await assert.rejects(submit(), TypeError);
    await assert.rejects(submit(), ApiError);
    assert.deepEqual(sent[0], sent[1]);
    assert.deepEqual(await submit(), { turn_id: "turn-123" });
    assert.notEqual(sent[1].request_id, sent[2].request_id);
    assert.notEqual(sent[1].idempotency_key, sent[2].idempotency_key);
});

test("会话隔离丢弃提交身份，其他写命令保留原来的失败策略", async () => {
    const commands = new Map();
    const invoke = (values, error, retain) => runCommand(commands, values, () => { throw error; }, retain);
    const submission = ["submit", null, "输入"];
    const offline = new TypeError("网络中断");
    await assert.rejects(invoke(submission, offline, retainTurnSubmission), TypeError);
    assert.equal(commands.size, 1);
    await assert.rejects(invoke(submission, new ApiError(409, { code: "session_recovery_required", retryable: false }),
        retainTurnSubmission), ApiError);
    assert.equal(commands.size, 0);
    await assert.rejects(invoke(["create", "标题"], new ApiError(400, { code: "validation" })), ApiError);
    assert.equal(commands.size, 0);
});
