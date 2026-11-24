import assert from "node:assert/strict";
import test from "node:test";
import { setImmediate as nextEvent } from "node:timers/promises";
import { ApiError } from "../api.mjs";
import { bindRuntimeApproval } from "../approvals.mjs";
import { SessionProjection } from "../events.mjs";

function fixture(sessionId, read) {
    const projection = new SessionProjection(sessionId);
    projection.restore({ session_id: sessionId, last_sequence: 0, snapshot_json: "{}" });
    projection.recordTurn({ turn_id: "turn-1", state: "WaitingApproval", state_version: 2 });
    return { projection, abort: new AbortController(), connection: { api: { pendingApproval: read } } };
}

function capsule(session_id) {
    return {
        approval_id: `approval-turn-${"a".repeat(32)}`, session_id, turn_id: "turn-1",
        turn_state_version: 2, action: "save_note", capability: "executor.save_note",
        plugin_id: "worker.note", plugin_version: "1.0.0", risk: "high",
        permissions: ["artifact:write"], parameter_digest: "b".repeat(64), expires_at: 2_000_000_000,
    };
}

function controls() {
    const nodes = new Map();
    return new Proxy({}, {
        get(_, id) {
            if (!nodes.has(id)) nodes.set(id, new EventTarget());
            return nodes.get(id);
        },
    });
}

test("审批卡片忽略已切换会话的迟到响应，切换时清除旧摘要", async () => {
    const oldReply = Promise.withResolvers();
    const old = fixture("old", (_, signal) => {
        assert.equal(signal, old.abort.signal);
        return oldReply.promise;
    });
    const current = fixture("current", async () => capsule("current"));
    let selection = old;
    const ui = controls();
    const approval = bindRuntimeApproval(ui, {
        getSelection: () => selection, canWrite: () => true,
        submitCommand: () => assert.fail("unexpected command"), onUnauthorized: assert.fail,
    });
    const oldRead = approval.observe(old);
    selection = current;
    old.abort.abort();
    approval.clear();
    await approval.observe(current);
    oldReply.resolve({ ...capsule("old"), action: "old-only-summary" });
    await oldRead;
    assert.equal(ui["approval-operation"].textContent, "save_note · executor.save_note");
    assert.equal(ui["approval-card"].hidden, false);
    approval.clear();
    assert.equal(ui["approval-card"].hidden, true);
    assert.equal(ui["approval-operation"].textContent, "");
});

test("未知提交结果只允许重试原决定，确认过期或冲突后提示刷新", async () => {
    let data = capsule("current");
    let deliveries = 0;
    const current = fixture("current", async () => data);
    current.connection.api.respondApproval = async (summary, choice, id, signal) => {
        assert.equal(summary, data);
        assert.equal(signal, current.abort.signal);
        assert.equal(choice, "approved");
        assert.equal(id.idempotency_key, "same-command");
        if (deliveries++ === 0) throw new TypeError("connection dropped");
        throw new ApiError(409, { retryable: false });
    };
    const ui = controls();
    let write = false;
    const approval = bindRuntimeApproval(ui, {
        getSelection: () => current, canWrite: () => write,
        submitCommand: (_, key, submit) => {
            assert.deepEqual(key, ["approval", data.approval_id, data.turn_state_version, "approved"]);
            return submit({ idempotency_key: "same-command" });
        },
        onUnauthorized: assert.fail,
    });
    const click = async id => {
        ui[id].dispatchEvent(new Event("click"));
        await nextEvent();
    };
    await approval.observe(current);
    assert.equal(ui["approval-allow"].disabled, true);
    await click("approval-allow");
    assert.equal(deliveries, 0);
    write = true;
    await approval.observe(current);
    assert.equal(ui["approval-allow"].disabled, false);
    await click("approval-allow");
    assert.match(ui["approval-status"].textContent, /重试原决定/);
    assert.equal(ui["approval-deny"].disabled, true);
    // TurnWaitingApproval 后跟随的审批事件不能解除对已发送决定的锁定。
    current.projection.approvalSequence = 1;
    await approval.observe(current);
    assert.equal(ui["approval-deny"].disabled, true);
    await click("approval-deny");
    assert.equal(deliveries, 1);
    await click("approval-allow");
    assert.equal(deliveries, 2);
    assert.equal(ui["approval-actions"].hidden, true);
    assert.match(ui["approval-status"].textContent, /已变化/);

    data = { ...data, expires_at: 1 };
    await click("approval-refresh");
    await click("approval-allow");
    assert.equal(deliveries, 2);
    assert.match(ui["approval-status"].textContent, /已过期/);
});

test("审批持久事件只触发摘要刷新，事件列表不采集其附加文本", () => {
    const { projection } = fixture("current", async () => null);
    projection.accept({
        durability: "durable", event_type: "ApprovalRequested", session_id: "current", turn_id: "turn-1",
        sequence: 1, cursor: "current:1", payload: { text: "not an approval summary" },
    });
    assert.equal(projection.approvalSequence, 1);
    assert.equal(projection.events.at(-1).text, undefined);
});

test("显式不可重试的审批 503 只允许刷新事实，不再发送原决定", async () => {
    let deliveries = 0;
    let reads = 0;
    const summary = capsule("current");
    const current = fixture("current", async () => ++reads === 1 ? summary : null);
    current.connection.api.respondApproval = async () => {
        deliveries++;
        throw new ApiError(503, { retryable: false });
    };
    const ui = controls();
    const approval = bindRuntimeApproval(ui, {
        getSelection: () => current, canWrite: () => true,
        submitCommand: (_, __, submit) => submit({ idempotency_key: "command" }), onUnauthorized: assert.fail,
    });
    await approval.observe(current);
    const click = async id => {
        ui[id].dispatchEvent(new Event("click"));
        await nextEvent();
    };
    await click("approval-allow");
    assert.equal(ui["approval-actions"].hidden, true);
    assert.equal(ui["approval-refresh"].hidden, false);
    assert.match(ui["approval-status"].textContent, /核对/);
    await click("approval-allow");
    assert.equal(deliveries, 1);
    await click("approval-refresh");
    assert.equal(reads, 2);
    assert.equal(ui["approval-actions"].hidden, true);
});
