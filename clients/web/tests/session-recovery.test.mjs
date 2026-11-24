import assert from "node:assert/strict";
import { test } from "node:test";
import { ApiError } from "../api.mjs";
import { followSession, SessionProjection, sessionRecoverySummary } from "../events.mjs";

const snapshot = (session_id, fields = {}) => ({
    session_id, state: "Active", state_version: 0, last_sequence: 0, ...fields,
});
const recovery = {
    state: "RecoveryError", issue_code: "event_payload_digest_mismatch", revision: 4, sequence: 1,
};

test("隔离仅冻结本会话，忽略不可信快照正文并兼容无恢复字段的旧快照", async () => {
    const broken = new SessionProjection("broken");
    const healthy = new SessionProjection("healthy");
    const records = [];
    await followSession({
        async snapshot(id) {
            return snapshot(id, { recovery, snapshot_json: "不可信的快照正文" });
        },
        events: () => assert.fail("隔离会话不能订阅"),
        eventPage: () => assert.fail("隔离会话不能分页"),
    }, broken, { state: label => records.push(label), retry: () => assert.fail("隔离会话不能自动重试") });
    assert.equal(broken.recoveryBlocked, true);
    assert.equal(broken.acceptsTurns, false);
    assert.equal(broken.lifecycleAction, undefined);
    assert.equal(broken.snapshot.snapshot_json, undefined);
    assert.equal(broken.recovery.revision, 4);
    assert.equal(broken.recovery.sequence, 1);
    assert.match(sessionRecoverySummary(broken.recovery), /完整性校验/);
    assert.deepEqual(records, ["连接中", "待恢复"]);
    healthy.restore(snapshot("healthy"));
    assert.equal(healthy.acceptsTurns, true);
    assert.equal(healthy.recoveryBlocked, false);
});

for (const streaming of [true, false]) {
    test(`会话恢复 409 停止${streaming ? "流订阅" : "分页"}，并更新恢复提示`, async () => {
        let reads = 0;
        let attempts = 0;
        const projection = new SessionProjection("broken");
        const conflict = async () => {
            attempts++;
            throw new ApiError(409, { code: "session_recovery_required", detail: "内部路径", retryable: false });
        };
        await followSession({
            async snapshot(id) {
                return snapshot(id, ++reads === 1 ? {} : { state: "Recovering",
                    state_version: 1, recovery: { ...recovery, state: "Recovering", sequence: null } });
            },
            events: streaming ? conflict : () => assert.fail("不应订阅"),
            eventPage: streaming ? () => assert.fail("不应分页") : conflict,
        }, projection, { streaming, retry: () => assert.fail("不得按过期游标重试") });
        assert.equal(attempts, 1);
        assert.equal(reads, 2);
        assert.equal(projection.recoveryBlocked, true);
        assert.equal(projection.recovery.state, "Recovering");
        assert.equal(projection.recovery.sequence, null);
        projection.restore(snapshot("broken", { state_version: 99 }));
        assert.equal(projection.recoveryBlocked, true);
    });
}

test("过期游标仍可重读快照，未知原因只使用脱敏占位", async () => {
    const controller = new AbortController();
    const projection = new SessionProjection("s");
    let attempts = 0;
    let retries = 0;
    await followSession({
        async snapshot(id) { return snapshot(id, { last_sequence: 4 }); },
        async events() {
            if (++attempts === 1) throw new ApiError(409, { code: "conflict" });
            controller.abort();
            return new ReadableStream({ start(stream) { stream.close(); } });
        },
    }, projection, { signal: controller.signal, retry: async () => { retries++; } });
    assert.equal(attempts, 2);
    assert.equal(retries, 1);
    assert.equal(projection.recoveryBlocked, false);
    assert.doesNotMatch(sessionRecoverySummary({ issueCode: "logs/private/path" }), /logs|private|path/);
});

test("隔离状态会移除已投影正文、分支和已知 Turn，忽略迟到的结果", () => {
    const projection = new SessionProjection("s");
    projection.restore(snapshot("s", { last_sequence: 2, snapshot_json: JSON.stringify({
        active_turns: [{ turn_id: "t", state: "Running", state_version: 1 }],
        messages: [{ role: "assistant", turn_id: "t", message_id: "m" }],
    }) }));
    assert.equal(projection.outputs.size, 1);
    projection.requireRecovery();
    projection.recordTurn({ turn_id: "t", state: "Completed", state_version: 2 });
    assert.equal(projection.turns.size, 0);
    assert.equal(projection.outputs.size, 0);
    assert.equal(projection.branches.records.size, 0);
    assert.equal(projection.sequence, 0);
});

test("旧快照的恢复状态仍被识别，较旧响应不能回退恢复阶段", async () => {
    const projection = new SessionProjection("s");
    await followSession({
        async snapshot(id) { return snapshot(id, { state: "Recovering" }); },
        events: () => assert.fail("不能订阅"),
    }, projection, { retry: () => assert.fail("不能自动重试") });
    assert.deepEqual(projection.recovery,
        { state: "Recovering", revision: undefined, sequence: null, issueCode: undefined });
    projection.restore(snapshot("s", { recovery: { ...recovery, revision: 6, state: "Recovering" } }));
    projection.restore(snapshot("s", { recovery }));
    assert.equal(projection.recovery.state, "Recovering");
    assert.equal(projection.recovery.revision, 6);
});

test("隔离已确认但摘要暂不可用时保持只读，不泄露读取失败原因", async () => {
    const projection = new SessionProjection("s");
    let reads = 0;
    await followSession({
        async snapshot(id) {
            if (++reads === 2) throw new ApiError(503, { detail: "private-database-path" });
            return snapshot(id);
        },
        async events() { throw new ApiError(409, { code: "session_recovery_required" }); },
    }, projection, { retry: () => assert.fail("不能自动重试") });
    assert.equal(projection.recoveryBlocked, true);
    assert.equal(projection.acceptsTurns, false);
    assert.equal(sessionRecoverySummary(projection.recovery), "会话回放完整性待复核");
});
