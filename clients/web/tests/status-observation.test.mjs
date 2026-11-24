import assert from "node:assert/strict";
import { test } from "node:test";
import { ApiClient } from "../api.mjs";
import {
    describeWorkerDependencies, describeWorkerFault, renderBackupOperations, renderObservations,
} from "../status-observation.mjs";

const observation = {
    cordis: { active_fibers: 1, pending_fibers: 0, transitioning_fibers: 0, unavailable_fibers: 0 },
    activity: { active_turns: 1, queued_turns: 2 },
    sqlite: { allocated_bytes: 8192, reusable_bytes: 4096 },
};
const delivery = (active, sampled, pending, max) => ({
    active_connections: active, sampled_connections: sampled,
    pending_durable_events: pending, max_pending_durable_events: max,
});
const eventDelivery = {
    sse: delivery(3, 2, 7, 5),
    native_websocket: delivery(1, 1, 0, 0),
    browser_websocket: delivery(2, 0, 0, 0),
};

test("Worker 状态描述忽略额外字段，原型字段不能代替必填字段", () => {
    const fault = { origin: "host", code: "invalid_reply", observed_at_unix_seconds: 1_700_000_000 };
    const dependencies = { state: "degraded", bound_services: 0, missing_optional_services: 1 };
    for (const [describe, known] of [[describeWorkerFault, fault], [describeWorkerDependencies, dependencies]]) {
        const expected = describe(known);
        assert.equal(typeof expected, "string");
        assert.equal(describe({ ...known, future_field: "unused" }), expected);
        assert.equal(describe(Object.assign(Object.create(known), { future_field: "unused" })), undefined);
    }
});

test("状态接口兼容旧服务，拒绝不一致的 SQLite 页指标与负数队列", async () => {
    let response = { status: "ready", active_sessions: 2 };
    const client = new ApiClient("fixture-token", async () => Response.json(response));
    assert.deepEqual(await client.status(), response);
    response = { ...response, observations: structuredClone(observation) };
    assert.deepEqual((await client.status()).observations, observation);
    response.observations.sqlite.reusable_bytes = 12288;
    await assert.rejects(client.status(), /运行观测/);
    response.observations.sqlite.reusable_bytes = 4096;
    response.observations.activity.queued_turns = -1;
    await assert.rejects(client.status(), /运行观测/);
});

test("事件积压校验每种传输的服务端观测及覆盖数，忽略新增可选字段", async () => {
    let response = { status: "ready", observations: observation };
    const client = new ApiClient("fixture-token", async () => Response.json(response));
    assert.equal((await client.status()).observations.event_delivery, undefined);
    response = { status: "ready", observations: { ...observation, event_delivery: {
        ...eventDelivery, sse: { ...eventDelivery.sse, optional_field: true }, future_transport: {},
    } } };
    assert.equal((await client.status()).observations.event_delivery.sse.pending_durable_events, 7);
    for (const sse of [null, {}, delivery(0, 1, 0, 0), delivery(1, 0, 1, 1),
        delivery(1, 1, -1, 0), delivery(1, 1, 0, 1), delivery(2, 2, 7, 0), delivery(1, 1, 7, 5),
    ]) {
        response.observations.event_delivery = { ...eventDelivery, sse };
        await assert.rejects(client.status(), /运行观测/);
    }
});

test("面板保留真实零值，清除维护态与断连后的旧观测", () => {
    const ids = ["cordis-summary", "activity-summary", "sqlite-summary", "event-delivery-summary"];
    const ui = Object.fromEntries(ids.map(id => [id, {}]));
    renderObservations(ui, { ...observation, activity: { active_turns: 0, queued_turns: 2 }, event_delivery: eventDelivery });
    assert.match(ui["activity-summary"].textContent, /全局活动 Turn 0 · 等待队列 2/);
    assert.match(ui["sqlite-summary"].textContent, /已用 4,096 \/ 已分配 8,192/);
    const events = ui["event-delivery-summary"];
    assert.equal(events.hidden, false);
    assert.match(events.textContent, /服务端待投递事件.*客户端确认/);
    assert.match(events.textContent, /SSE 7 条.*单连接最多 5 条.*已观测 2\/3 条连接/);
    assert.match(events.textContent, /原生 WebSocket 0 条.*已观测 1\/1 条连接/);
    assert.match(events.textContent, /浏览器 WebSocket 暂无观测.*0\/2 条连接/);
    renderObservations(ui, { ...observation, event_delivery: { ...eventDelivery, browser_websocket: delivery(0, 0, 0, 0) } });
    assert.match(events.textContent, /浏览器 WebSocket 无活跃连接/);
    renderObservations(ui, { cordis: observation.cordis });
    assert.equal(ui["cordis-summary"].hidden, false);
    assert.deepEqual(ui["activity-summary"], { hidden: true, textContent: "" });
    assert.deepEqual(ui["sqlite-summary"], { hidden: true, textContent: "" });
    assert.deepEqual(events, { hidden: true, textContent: "" });
    renderObservations(ui);
    assert.deepEqual(ui["cordis-summary"], { hidden: true, textContent: "" });
});

test("备份状态显示实际保留策略和只读恢复耗时，缺少记录时隐藏", () => {
    const retention = {};
    const recovery = {};
    const ui = { "backup-retention": retention, "backup-recovery": recovery };
    const verified = {
        duration_millis: 123,
        completed_at_unix_seconds: 1_700_000_000,
        reached: "read_only_maintenance",
    };
    renderBackupOperations(ui, { backup_retention_days: 18, last_backup_recovery: verified });
    assert.equal(retention.hidden, false);
    assert.match(retention.textContent, /自动备份与 WAL 常规保留 18 天.*手动备份由操作者保留/);
    assert.equal(recovery.hidden, false);
    assert.match(recovery.textContent, /123 毫秒.*只读维护/);

    renderBackupOperations(ui, { last_backup_recovery: { ...verified, reached: "ready" } });
    assert.deepEqual(retention, { hidden: true, textContent: "" });
    assert.deepEqual(recovery, { hidden: true, textContent: "" });
    renderBackupOperations(ui, { last_backup_recovery: { ...verified, duration_millis: 0 } });
    assert.match(recovery.textContent, /0 毫秒/);
    renderBackupOperations(ui);
    assert.deepEqual(recovery, { hidden: true, textContent: "" });
});
