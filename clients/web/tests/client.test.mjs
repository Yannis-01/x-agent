import { test } from "node:test";
import assert from "node:assert/strict";
import { ApiClient, ApiError } from "../api.mjs";
import { SessionProjection, decodeEvents, followSession } from "../events.mjs";

test("HTTP 错误保留 Problem Details 关联、限流和详情，并相信实际 HTTP 状态", async () => {
    const problem = { type: "https://codeagent/errors/rate_limited", title: "Rate limited", status: 409,
        code: "rate_limited", detail: "慢一点", instance: "/api/v1/sessions/s/turns", request_id: "req-42",
        retryable: true, retry_after: 3, details: { queue_capacity: "8" } };
    const api = new ApiClient("local", async () => Response.json(problem, { status: 429 }));
    await assert.rejects(api.submitTurn("s", "输入", { request_id: "req-42", idempotency_key: "k" }), error => {
        assert.ok(error instanceof ApiError);
        assert.equal(error.status, 429);
        assert.equal(error.type, problem.type);
        assert.equal(error.title, problem.title);
        assert.equal(error.message, problem.detail);
        assert.equal(error.detail, problem.detail);
        assert.equal(error.instance, problem.instance);
        assert.equal(error.request_id, problem.request_id);
        assert.equal(error.retry_after, 3);
        assert.equal(error.retryable, true);
        assert.deepEqual(error.details, problem.details);
        return true;
    });
});

function stream(...chunks) {
    return new ReadableStream({
        start(controller) {
            for (const chunk of chunks) controller.enqueue(chunk);
            controller.close();
        },
    });
}

function event(sequence, version = sequence) {
    return {
        event_id: `event-${sequence}`, session_id: "s", cursor: `s:${sequence}`,
        event_type: "TurnStarted", durability: "durable", sequence,
        turn_id: "turn", payload_json: JSON.stringify({ state: "Running", state_version: version }),
    };
}

test("增量接收 CRLF、多行和 UTF-8，忽略未结束帧", async () => {
    const encoder = new TextEncoder();
    const frame = encoder.encode(": keepalive\r\nid: s:2\r\nevent: TurnStarted\r\ndata: {\r\ndata: \"text\":\"你好\"}\r\n\r\ndata: dropped");
    const events = await Array.fromAsync(decodeEvents(stream(...Array.from(frame, value => Uint8Array.of(value)))));
    assert.deepEqual(events, [{ id: "s:2", type: "TurnStarted", data: "{\n\"text\":\"你好\"}" }]);
});

test("单独 CR 可结束 SSE 帧，提前停止会释放底层流", async () => {
    const encoder = new TextEncoder();
    const closed = stream(encoder.encode("data: complete\r\r"));
    assert.deepEqual(await Array.fromAsync(decodeEvents(closed)), [{ id: "", type: "message", data: "complete" }]);
    let cancelled = false;
    const open = new ReadableStream({
        start(controller) { controller.enqueue(encoder.encode("data: first\n\n")); },
        cancel() { cancelled = true; },
    });
    for await (const event of decodeEvents(open)) {
        assert.equal(event.data, "first");
        break;
    }
    assert.equal(cancelled, true);
});

test("状态从快照和有序持久事实读取，忽略重复、旧版本及实时游标", () => {
    const projection = new SessionProjection("s");
    projection.restore({
        session_id: "s", last_sequence: 1, snapshot_json: JSON.stringify({
            active_turns: [{ turn_id: "turn", state: "Admitted", state_version: 1 }],
        }),
    });
    assert.equal(projection.accept(event(2, 3)), true);
    assert.equal(projection.accept(event(2, 3)), false);
    assert.equal(projection.accept({
        ...event(3), durability: "transient", sequence: undefined, cursor: undefined,
    }), true);
    assert.equal(projection.cursor, "s:2");
    assert.equal(projection.accept(event(3, 2)), true);
    assert.equal(projection.turns.get("turn").state_version, 3);
    projection.recordTurn({ turn_id: "turn", state: "Admitted", state_version: 3 });
    assert.equal(projection.turns.get("turn").state, "Running");
    assert.throws(() => projection.accept(event(5)), /顺序/);
    assert.throws(() => projection.accept({ ...event(4), session_id: "other" }), /会话/);
});

test("会话操作由快照和持久版本驱动，活动 Turn 期间禁用归档", () => {
    const projection = new SessionProjection("s");
    assert.equal(projection.lifecycleAction, undefined);
    assert.equal(projection.acceptsTurns, false);
    const snapshot = { session_id: "s", last_sequence: 0, state: "Active", state_version: 0 };
    projection.restore(snapshot);
    assert.equal(projection.lifecycleAction, "archive");
    assert.equal(projection.acceptsTurns, true);
    projection.accept(event(1));
    assert.equal(projection.lifecycleAction, undefined);
    projection.recordTurn({ turn_id: "turn", state: "Completed", state_version: 2 });
    assert.equal(projection.lifecycleAction, "archive");
    projection.accept({
        ...event(2), turn_id: undefined, event_type: "SessionArchived",
        payload: { state: "Archived", state_version: 1 },
    });
    assert.equal(projection.lifecycleAction, "restore");
    assert.equal(projection.acceptsTurns, false);
    projection.restore(snapshot);
    assert.equal(projection.lifecycleAction, "restore");
    assert.equal(projection.recordSession({ session_id: "other", state: "Active", state_version: 20 }), false);
    assert.equal(projection.recordSession({ session_id: "s", state: "Active", state_version: 2 }), true);
    assert.equal(projection.lifecycleAction, "archive");
});

test("归档和恢复请求绑定会话、版本及 CSRF，拒绝错误回执", async () => {
    const nonce = "a".repeat(64);
    const bearer = "b".repeat(64);
    const csrf = "c".repeat(64);
    const signal = new AbortController().signal;
    const command = { request_id: "req", idempotency_key: "key" };
    const calls = [];
    let receipt = { session_id: "s/1", state: "Archived", state_version: 2 };
    const api = await ApiClient.redeem("device", nonce, signal, async (path, request) => {
        if (path.endsWith("/redeem")) return Response.json({ token: bearer, csrf_token: csrf, expires_at: 1_900_000_000 });
        calls.push([path, request]);
        return Response.json(receipt);
    });
    assert.deepEqual(await api.sessionLifecycle("s/1", "archive", 1, command, signal), receipt);
    const [[path, request]] = calls;
    assert.equal(path, "/api/v1/sessions/s%2F1/archive");
    assert.equal(request.method, "POST");
    assert.equal(request.headers.get("authorization"), `Bearer ${bearer}`);
    assert.equal(request.headers.get("x-codeagent-csrf"), csrf);
    assert.equal(request.signal, signal);
    assert.deepEqual(JSON.parse(request.body), { ...command, state_version: 1 });
    await assert.rejects(api.sessionLifecycle("s/1", "restore", 1, command, signal), /回执/);
    receipt = { session_id: "other", state: "Active", state_version: 2 };
    await assert.rejects(api.sessionLifecycle("s/1", "restore", 1, command, signal), /回执/);
    receipt = { session_id: "s/1", state: "Active", state_version: 3 };
    await assert.rejects(api.sessionLifecycle("s/1", "restore", 1, command, signal), /回执/);
    assert.equal(calls[1][0], "/api/v1/sessions/s%2F1/restore");
    await assert.rejects(api.sessionLifecycle("s/1", "delete", 1, command, signal), /会话操作/);
    await assert.rejects(api.sessionLifecycle("s/1", "archive", -1, command, signal), /版本/);
    assert.equal(calls.length, 4);
});

test("API 显式带上凭据并使用同源、写请求幂等键与版本", async () => {
    const calls = [];
    const api = new ApiClient("temporary-token", async (url, options) => {
        calls.push([url, options]);
        return Response.json({ state: "Cancelled" });
    });
    const command = { request_id: "req", idempotency_key: "key" };
    await api.cancelTurn("t/1", 4, "用户取消", command);
    const [[url, request]] = calls;
    assert.equal(url, "/api/v1/turns/t%2F1/cancel");
    assert.equal(request.credentials, "omit");
    assert.equal(request.mode, "same-origin");
    assert.equal(request.redirect, "error");
    assert.equal(request.headers.get("authorization"), "Bearer temporary-token");
    assert.deepEqual(JSON.parse(request.body), { ...command, reason: "用户取消", state_version: 4 });
    api.close();
    await assert.rejects(api.status(), /已断开/);
});

test("备份状态使用会话专属的同源 GET，保留零游标和未知主库位置", async () => {
    const session = "session/1";
    const signal = new AbortController().signal;
    const value = {
        last_successful_full_backup_unix_seconds: 1_700_000_000,
        recoverable_cursor: "session/1:0",
        current_cursor: null,
    };
    const api = new ApiClient("temporary-token", async (path, request) => {
        assert.equal(path, "/api/v1/sessions/session%2F1/backup");
        assert.equal(request.method, "GET");
        assert.equal(request.headers.get("authorization"), "Bearer temporary-token");
        assert.equal(request.cache, "no-store");
        assert.equal(request.mode, "same-origin");
        assert.equal(request.signal, signal);
        return Response.json(value);
    });
    assert.deepEqual(await api.sessionBackup(session, signal), value);
});

test("拒绝越界、非规范和其他会话的备份游标", async () => {
    const value = {
        last_successful_full_backup_unix_seconds: 1_700_000_000,
        recoverable_cursor: null,
        current_cursor: "s:1",
    };
    let calls = 0;
    const api = new ApiClient("temporary-token", async () => {
        calls++;
        return Response.json(value);
    });
    for (const id of ["", ".", ".."]) await assert.rejects(api.sessionBackup(id), /会话标识/);
    assert.equal(calls, 0);
    for (const cursor of ["other:1", "s:-1", "s:01", "s:9223372036854775808"]) {
        value.recoverable_cursor = cursor;
        await assert.rejects(api.sessionBackup("s"), /备份状态/);
    }
    value.recoverable_cursor = null;
    assert.equal((await api.sessionBackup("s")).recoverable_cursor, null);
    value.current_cursor = "other:1";
    await assert.rejects(api.sessionBackup("s"), /备份状态/);
    value.current_cursor = "s:9223372036854775807";
    assert.equal((await api.sessionBackup("s")).current_cursor, value.current_cursor);
});

test("备份时间范围必须来自同一会话的未备份事件", async () => {
    const window = { earliest_unix_millis: 1_795_305_600_000, latest_unix_millis: 1_795_305_600_001 };
    const value = {
        last_successful_full_backup_unix_seconds: 1_700_000_000,
        recoverable_cursor: "s:9223372036854775806",
        current_cursor: "s:9223372036854775807",
        possible_event_loss_window: window,
    };
    const api = new ApiClient("temporary-token", async () => Response.json(value));
    assert.deepEqual((await api.sessionBackup("s")).possible_event_loss_window, window);
    for (const invalid of [
        { ...window, earliest_unix_millis: window.latest_unix_millis + 1 },
        { ...window, latest_unix_millis: 8_640_000_000_000_001 },
        { ...window, latest_unix_millis: "1795305600001" },
        { ...window, unverified: true },
    ]) {
        value.possible_event_loss_window = invalid;
        await assert.rejects(api.sessionBackup("s"), /备份状态/);
    }
    value.possible_event_loss_window = window;
    value.last_successful_full_backup_unix_seconds = null;
    await assert.rejects(api.sessionBackup("s"), /备份状态/);
    value.last_successful_full_backup_unix_seconds = 1_700_000_000;
    value.current_cursor = value.recoverable_cursor;
    await assert.rejects(api.sessionBackup("s"), /备份状态/);
    value.current_cursor = null;
    await assert.rejects(api.sessionBackup("s"), /备份状态/);
    value.possible_event_loss_window = null;
    assert.equal((await api.sessionBackup("s")).possible_event_loss_window, null);
});

test("浏览器使用同源 POST 兑换，且只在认证写请求附带 CSRF proof", async () => {
    const calls = [];
    const nonce = "a".repeat(64);
    const secret = "b".repeat(64);
    const proof = "c".repeat(64);
    const signal = new AbortController().signal;
    const api = await ApiClient.redeem("device-1", nonce, signal, async (path, request) => {
        calls.push([path, request]);
        return Response.json(path.endsWith("/redeem")
            ? { token: secret, csrf_token: proof, expires_at: 2_000_000_000 }
            : {});
    });
    await api.status();
    await api.createSession("新会话", { request_id: "req", idempotency_key: "key" });
    const [[path, exchange], [, read], [, write]] = calls;
    assert.equal(path, "/api/v1/auth/browser/redeem");
    assert.equal(exchange.method, "POST");
    assert.equal(exchange.mode, "same-origin");
    assert.equal(exchange.credentials, "omit");
    assert.equal(exchange.redirect, "error");
    assert.equal(exchange.cache, "no-store");
    assert.equal(exchange.signal, signal);
    assert.equal(exchange.headers.get("authorization"), null);
    assert.deepEqual(JSON.parse(exchange.body), { device_id: "device-1", nonce });
    assert.equal(read.headers.get("x-codeagent-csrf"), null);
    assert.equal(write.headers.get("x-codeagent-csrf"), proof);
    assert.equal(write.headers.get("authorization"), `Bearer ${secret}`);
    api.close();
    await assert.rejects(api.status(), /已断开/);
});

test("拒绝格式无效的引导响应，不回显服务端返回的凭据", async () => {
    const nonce = "d".repeat(64);
    await assert.rejects(ApiClient.redeem("device-1", nonce, undefined,
        async () => Response.json({ detail: nonce }, { status: 401 })),
    error => error.status === 401 && !error.message.includes(nonce));
    await assert.rejects(ApiClient.redeem("device-1", nonce, undefined,
        async () => Response.json({ token: nonce })), /无效的浏览器凭据/);
});

test("事件续订在首次连接与重连前取快照，保留已收到的较新游标", async () => {
    const encoder = new TextEncoder();
    const trace = [];
    const abort = new AbortController();
    const projection = new SessionProjection("s");
    const snapshots = [1, 1];
    const api = {
        async snapshot() {
            trace.push("snapshot");
            return { session_id: "s", last_sequence: snapshots.shift(), snapshot_json: null };
        },
        async events(_, cursor) {
            trace.push(cursor);
            const sequence = trace.length === 2 ? 2 : 3;
            return stream(encoder.encode(`id: s:${sequence}\ndata: ${JSON.stringify(event(sequence))}\n\n`));
        },
    };
    await followSession(api, projection, {
        signal: abort.signal,
        update: () => { if (projection.sequence === 3) abort.abort(); },
        retry: async () => {},
    });
    assert.deepEqual(trace, ["snapshot", "s:1", "snapshot", "s:2"]);
});

test("失效游标回到快照，凭据失效停止重试", async () => {
    const trace = [];
    const projection = new SessionProjection("s");
    projection.restore({ session_id: "s", last_sequence: 9, snapshot_json: null });
    const api = {
        async snapshot() {
            trace.push("snapshot");
            return { session_id: "s", last_sequence: 2, snapshot_json: null };
        },
        async events(_, cursor) {
            trace.push(cursor);
            throw new ApiError(cursor === "s:9" ? 409 : 401, { detail: "stopped" });
        },
    };
    await assert.rejects(followSession(api, projection, { retry: async () => {} }), { status: 401 });
    assert.deepEqual(trace, ["snapshot", "s:9", "snapshot", "s:2"]);
});

test("失效游标使用同会话错误快照，缺失或错配的投影继续独立查询", async () => {
    const snapshot = { session_id: "s", state: "Active", state_version: 1, last_sequence: 2,
        snapshot_id: "snap", schema_version: "1", optional_extension: true,
        snapshot_json: JSON.stringify({
            session: { session_id: "s" }, last_sequence: 2,
            active_turns: [{ turn_id: "turn", state: "Suspended", state_version: 1 }],
            messages: [{ role: "assistant", message_id: "answer", turn_id: "turn" }],
        }),
    };
    for (const replacement of [
        { cursor: "s:2", snapshot },
        { cursor: "s:2", snapshot: { ...snapshot, session_id: "other" } },
        { cursor: "s:4", snapshot },
        { cursor: "s:2", snapshot: { session_id: "s", last_sequence: 2 } },
        { cursor: "s:2", snapshot: { ...snapshot, snapshot_json: '{"active_turns":{}}' } },
        { cursor: "s:2", snapshot: { ...snapshot, snapshot_json: '{"active_turns":[{}]}' } },
        { cursor: "s:2", snapshot: { ...snapshot, snapshot_json: '{"messages":[{"role":"assistant"}]}' } },
        { cursor: "s:2", snapshot: { ...snapshot, snapshot_json: '{"session":{"session_id":"other"}}' } },
        { cursor: "s:2", snapshot: { ...snapshot, state: "RecoveryError" } },
    ]) {
        const valid = replacement.snapshot === snapshot && replacement.cursor === "s:2";
        const projection = new SessionProjection("s");
        const stop = new AbortController();
        const attempted = [];
        let reads = 0;
        const api = {
            async snapshot() {
                reads++;
                return { session_id: "s", state: "Active", state_version: 1, last_sequence: reads === 1 ? 9 : 3 };
            },
            async events(_, cursor) {
                attempted.push(cursor);
                if (attempted.length === 1) {
                    throw new ApiError(409, { code: "conflict", retryable: false, ...replacement });
                }
                stop.abort();
                return new ReadableStream();
            },
        };
        await followSession(api, projection, { signal: stop.signal, retry: async () => {} });
        assert.deepEqual(attempted, ["s:9", valid ? "s:2" : "s:3"]);
        assert.equal(reads, valid ? 1 : 2);
    }
});

test("从失效游标回拨时替换会话版本和分支目录", () => {
    const projection = new SessionProjection("s");
    const snapshot = (sequence, version, state, fork) => ({
        session_id: "s", last_sequence: sequence, state_version: version, state,
        branch_catalog: { last_sequence: sequence, branches: [
            { branch_id: "branch-s", parent_branch_id: null, latest_fork_event_id: fork },
        ] },
    });
    projection.restore(snapshot(8, 7, "Archived", "new-fork"));
    projection.accept({
        session_id: "s", sequence: 9, cursor: "s:9", durability: "durable", event_type: "BranchCreated",
    });
    projection.restore(snapshot(3, 2, "Active", "restored-fork"), true);
    assert.deepEqual(projection.sessionState, { state: "Active", state_version: 2 });
    assert.equal(projection.branches.selected.latest_fork_event_id, "restored-fork");
    assert.equal(projection.branchCreatedSequence, 0);
    assert.equal(projection.cursor, "s:3");
});

test("SSE 未启用时从当前游标读取分页，退出时使用同一中止信号", async () => {
    const trace = [];
    const abort = new AbortController();
    const projection = new SessionProjection("s");
    const api = {
        async snapshot() {
            trace.push("snapshot");
            return { session_id: "s", last_sequence: 1, snapshot_json: null };
        },
        async eventPage(session, cursor, signal) {
            assert.equal(session, "s");
            assert.equal(signal, abort.signal);
            trace.push(cursor);
            const sequence = cursor === "s:1" ? 2 : 3;
            return { session_id: "s", events: [event(sequence)], has_more: sequence === 2, next_cursor: `s:${sequence}` };
        },
        async events() {
            assert.fail("禁用 SSE 后不发起流请求");
        },
    };
    await followSession(api, projection, {
        streaming: false,
        signal: abort.signal,
        update: () => { if (projection.sequence === 3) abort.abort(); },
        retry: async () => { throw new Error("分页不应因 SSE 路由失败进入重试"); },
    });
    assert.deepEqual(trace, ["snapshot", "s:1", "s:2"]);
});

test("能力检测和分页请求沿用固定同源 API", async () => {
    const calls = [];
    const api = new ApiClient("temporary-token", async (url, options) => {
        calls.push([url, options.headers.get("authorization")]);
        return Response.json({ transports: ["http"] });
    });
    assert.deepEqual((await api.capabilities()).transports, ["http"]);
    await api.eventPage("s/a", "s/a:3");
    assert.deepEqual(calls, [
        ["/api/v1/capabilities", "Bearer temporary-token"],
        ["/api/v1/sessions/s%2Fa/events?limit=100&cursor=s%2Fa%3A3", "Bearer temporary-token"],
    ]);
});

test("重开会话可从快照恢复输出引用，并只接受当前会话的持久完成事实", () => {
    const projection = new SessionProjection("s");
    projection.restore({
        session_id: "s", last_sequence: 1, snapshot_json: JSON.stringify({
            messages: [
                { message_id: "recent", turn_id: "t1", role: "assistant" },
                { message_id: "input", turn_id: "t1", role: "user" },
            ],
        }),
    });
    assert.deepEqual([...projection.outputs], [["recent", "t1"]]);
    assert.equal(projection.accept({ ...event(2), event_type: "TurnCompleted",
        payload: { state: "Completed", state_version: 4, output_message_id: "next" } }), true);
    assert.equal(projection.accept({ ...event(3), event_type: "TurnCompleted", durability: "transient",
        payload: { output_message_id: "not-durable" } }), true);
    assert.deepEqual([...projection.outputs], [["recent", "t1"], ["next", "turn"]]);
    assert.throws(() => projection.accept({ ...event(3), session_id: "different",
        event_type: "TurnCompleted", payload: { output_message_id: "not-current" } }), /会话/);
});

test("读取助手正文沿用同源认证，并验证响应与请求绑定", async () => {
    const seen = [];
    const output = { session_id: "s", turn_id: "t1", message_id: "m/1", text: "<script>alert(1)</script>" };
    const api = new ApiClient("temporary-token", async (url, options) => {
        seen.push([url, options.headers.get("authorization"), options.cache, options.signal]);
        return Response.json(output);
    });
    const abort = new AbortController();
    assert.deepEqual(await api.getMessage("s", "m/1", abort.signal), output);
    assert.deepEqual(seen[0], ["/api/v1/sessions/s/messages/m%2F1", "Bearer temporary-token", "no-store", abort.signal]);
    output.session_id = "different";
    await assert.rejects(api.getMessage("s", "m/1"), /无效的消息/);
    output.session_id = "s";
    output.message_id = "different";
    await assert.rejects(api.getMessage("s", "m/1"), /无效的消息/);
});
