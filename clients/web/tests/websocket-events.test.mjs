import assert from "node:assert/strict";
import test from "node:test";
import { setImmediate as wait } from "node:timers/promises";
import { ApiClient, ApiError } from "../api.mjs";
import { followSession, SessionProjection } from "../events.mjs";

const token = "a".repeat(64);
const csrf = "b".repeat(64);
const ticket = "c".repeat(64);
const nonce = "d".repeat(64);

class Socket extends EventTarget {
    static instances = [];
    readyState = 0;
    closeCount = 0;
    constructor(url, protocols) {
        super();
        this.url = String(url);
        this.protocols = protocols;
        Socket.instances.push(this);
    }
    open(protocol = "codeagent.v1") {
        this.readyState = 1;
        this.protocol = protocol;
        this.dispatchEvent(new Event("open"));
    }
    frame(data) { this.dispatchEvent(new MessageEvent("message", { data })); }
    close() {
        if (this.readyState >= 2) return;
        this.closeCount++;
        this.readyState = 3;
        this.dispatchEvent(new Event("close"));
    }
}

function withSocket(t) {
    Socket.instances = [];
    const previous = [globalThis.WebSocket, globalThis.location];
    globalThis.WebSocket = Socket;
    globalThis.location = new URL("http://127.0.0.1:3456/ui");
    t.after(() => {
        [globalThis.WebSocket, globalThis.location] = previous;
    });
}

async function redeemed(getTicket) {
    return ApiClient.redeem("device", nonce, undefined, async (path, options) => {
        if (path.endsWith("/redeem")) return Response.json({ token, csrf_token: csrf, expires_at: 2_000_000_000 });
        return getTicket(path, options);
    });
}

test("只有兑码设备通过同源授权 POST 取一次性票据，凭据只交给子协议", async t => {
    withSocket(t);
    const legacy = new ApiClient(token, () => assert.fail("没有 CSRF proof 时不能请求票据"));
    await assert.rejects(legacy.websocketEvents("s"), /浏览器凭据/);
    const api = await redeemed((path, request) => {
        assert.equal(path, "/api/v1/sessions/s%2Fbranch/events/ws-ticket");
        assert.equal(request.method, "POST");
        assert.equal(request.mode, "same-origin");
        assert.equal(request.redirect, "error");
        assert.equal(request.credentials, "omit");
        assert.equal(request.headers.get("Authorization"), `Bearer ${token}`);
        assert.equal(request.headers.get("X-CodeAgent-CSRF"), csrf);
        assert.deepEqual(JSON.parse(request.body), {});
        return Response.json({ ticket });
    });
    globalThis.location = new URL("http://fixture:ignored@127.0.0.1:3456/ui");
    const opening = api.websocketEvents("s/branch", "s/branch:12");
    await wait();
    const socket = Socket.instances[0];
    assert.equal(socket.url, "ws://127.0.0.1:3456/api/v1/sessions/s%2Fbranch/events/browser-ws?cursor=s%2Fbranch%3A12");
    assert.deepEqual(socket.protocols, ["codeagent.v1", `ticket.${ticket}`]);
    assert.ok(![token, csrf, ticket].some(secret => socket.url.includes(secret)));
    socket.open();
    const reader = (await opening).getReader();
    socket.frame("frame");
    assert.deepEqual(await reader.read(), { value: "frame", done: false });
    api.close();
    await assert.rejects(reader.read(), { name: "AbortError" });
    assert.equal(socket.closeCount, 1);
});

test("拒绝错误票据和子协议，切换会话取消等待中的票据", async t => {
    withSocket(t);
    for (const bad of [ticket.toUpperCase(), `${ticket}\n`, "short"]) {
        const api = await redeemed(() => Response.json({ ticket: bad }));
        await assert.rejects(api.websocketEvents("s"), /票据/);
    }
    const deferred = Promise.withResolvers();
    let issuedSignal;
    const delayed = await redeemed((_, request) => { issuedSignal = request.signal; return deferred.promise; });
    const selection = new AbortController();
    const pending = delayed.websocketEvents("s", undefined, selection.signal);
    selection.abort();
    assert.equal(issuedSignal.aborted, true);
    deferred.resolve(Response.json({ ticket }));
    await assert.rejects(pending, { name: "AbortError" });
    assert.equal(Socket.instances.length, 0);

    const api = await redeemed(() => Response.json({ ticket }));
    const opening = api.websocketEvents("s");
    await wait();
    const socket = Socket.instances[0];
    socket.open(`ticket.${ticket}`);
    await assert.rejects(opening, /子协议/);
    assert.equal(socket.closeCount, 1);
});

const event = sequence => ({
    event_id: `e-${sequence}`, event_type: "TurnAccepted", event_version: 1,
    session_id: "s", turn_id: "t", sequence, cursor: `s:${sequence}`, durability: "durable",
    occurred_at: "2026-11-22T00:00:00Z", payload: { state: "Running", state_version: 1 },
});
const draft = { event_id: "preview", event_type: "Token", event_version: 1, session_id: "s", turn_id: "t",
    stream_sequence: 1, durability: "transient", occurred_at: "2026-11-22T00:00:00Z",
    payload: { text: "temporary", turn_state_version: 1, token_index: 1 } };
const snapshot = () => ({ session_id: "s", last_sequence: 1, snapshot_json: null });

test("WebSocket 优先于 SSE，断线先取快照并保留已收到的持久游标", async () => {
    const trace = [];
    let reads = 0;
    const cancel = new AbortController();
    const projection = new SessionProjection("s");
    const notices = [];
    let sawDraft = false;
    const api = {
        async snapshot() { trace.push("snapshot"); return snapshot(); },
        async websocketEvents(_, cursor) {
            trace.push(`ws ${cursor}`);
            const frames = reads++ === 0 ? [event(2), draft] : [event(3)];
            return (async function* () { for (const frame of frames) yield JSON.stringify(frame); })();
        },
        async events() { assert.fail("健康 WebSocket 不应建立 SSE"); },
        async eventPage() { assert.fail("健康 WebSocket 不应轮询"); },
    };
    await followSession(api, projection, {
        websocket: true, streaming: true, signal: cancel.signal,
        state: (label, transport) => notices.push([label, transport]),
        update: () => { if (projection.sequence === 3) cancel.abort(); },
        updatePreview: () => { if (projection.liveDrafts.size) sawDraft = true; },
        retry: async () => {
            assert.equal(reads, 1);
            assert.equal(projection.liveDrafts.size, 0);
        },
    });
    assert.deepEqual(trace, ["snapshot", "ws s:1", "snapshot", "ws s:2"]);
    assert.ok(notices.some(([label, transport]) => label === "已订阅" && transport === "websocket"));
    assert.equal(sawDraft, true);
    assert.equal(projection.sequence, 3);
});

test("WebSocket 开启失败后重新取快照，再按配置选择 SSE 或 HTTP", async () => {
    for (const streaming of [true, false]) {
        const trace = [];
        const cancel = new AbortController();
        const projection = new SessionProjection("s");
        projection.restore(snapshot());
        projection.accept(event(2));
        const api = {
            async snapshot() { trace.push("snapshot"); return snapshot(); },
            async websocketEvents(_, cursor) { trace.push(`ws ${cursor}`); throw new ApiError(404); },
            async eventPage(_, cursor) {
                trace.push(`page ${cursor}`);
                return { session_id: "s", events: [event(3)], has_more: false };
            },
            async events(_, cursor) {
                trace.push(`sse ${cursor}`);
                return new Response(`data: ${JSON.stringify(event(3))}\n\n`).body;
            },
        };
        await followSession(api, projection, {
            websocket: true, streaming, signal: cancel.signal,
            update: () => { if (projection.sequence === 3) cancel.abort(); },
            retry: async () => assert.fail("降级路径应能直接读取事件"),
        });
        assert.deepEqual(trace, ["snapshot", "ws s:2", "snapshot", streaming ? "sse s:2" : "page s:2"]);
    }
});

test("WebSocket 事件缺口不能推进游标或跳过 SSE 回放", async () => {
    const trace = [];
    const cancel = new AbortController();
    const projection = new SessionProjection("s");
    await followSession({
        async snapshot() { trace.push("snapshot"); return snapshot(); },
        async websocketEvents(_, cursor) {
            trace.push(`ws ${cursor}`);
            return (async function* () { yield JSON.stringify(event(2)); yield JSON.stringify(event(4)); })();
        },
        async events(_, cursor) {
            trace.push(`sse ${cursor}`);
            return new Response(`data: ${JSON.stringify(event(3))}\n\n`).body;
        },
    }, projection, {
        websocket: true, signal: cancel.signal,
        update: () => { if (projection.sequence === 3) cancel.abort(); },
        retry: async () => assert.fail("保留原游标的 SSE 回放应填补中间事件"),
    });
    assert.deepEqual(trace, ["snapshot", "ws s:1", "snapshot", "sse s:2"]);
    assert.equal(projection.sequence, 3);
});

test("票据拒绝鉴权或提示会话恢复时保留原有处理边界", async () => {
    const projection = new SessionProjection("s");
    const api = {
        async snapshot() { return snapshot(); },
        async websocketEvents() { throw new ApiError(401); },
        async events() { assert.fail("无效凭据不得回退到另一个流"); },
    };
    await assert.rejects(followSession(api, projection, { websocket: true }), { status: 401 });
    api.websocketEvents = async () => { throw new ApiError(409, { code: "session_recovery_required" }); };
    await followSession(api, projection, { websocket: true });
    assert.equal(projection.recoveryBlocked, true);
});
