import assert from "node:assert/strict";
import test from "node:test";
import { ApiClient, ApiError } from "../api.mjs";
import { bindMaintenanceView } from "../maintenance-view.mjs";

const report = { state: "RecoveryError", sessions_checked: 4, issues: 2, recoverable_turns: 1 };
const tick = () => new Promise(resolve => setImmediate(resolve));

test("恢复报告使用同源只读请求，只返回验证过的汇总字段", async () => {
    let response = { ...report, detail: "local internal path" };
    const signal = new AbortController().signal;
    const api = new ApiClient("a".repeat(64), async (url, options) => {
        assert.equal(url, "/api/v1/recovery");
        assert.equal(options.method, "GET");
        assert.equal(options.mode, "same-origin");
        assert.equal(options.signal, signal);
        assert.equal(options.headers.get("Authorization"), `Bearer ${"a".repeat(64)}`);
        return Response.json(response);
    });
    assert.deepEqual(await api.recovery(signal), report);
    response = { ...report, issues: -1 };
    await assert.rejects(api.recovery(signal), /无效/);
});

class Control extends EventTarget {
    click() { this.dispatchEvent(new Event("click")); }
}

function view() {
    const ui = Object.fromEntries(["maintenance-panel", "maintenance-report", "maintenance-refresh",
        "create-session", "session-title"].map(id => [id, new Control()]));
    const unauthorized = [];
    let connection;
    const bind = bindMaintenanceView(ui, { getConnection: () => connection,
        onUnauthorized: error => unauthorized.push(error) });
    return { ui, bind, unauthorized, set(current) { connection = current; bind.update(current); } };
}

test("只读面板只按操作者请求读取，拒绝时展示固定指引", async () => {
    const { ui, set, unauthorized } = view();
    let calls = 0;
    const current = { readOnly: true, abort: new AbortController(), api: {
        async recovery() { calls++; throw new ApiError(403, { detail: "internal path" }); },
    } };
    ui["session-title"].value = "待提交";
    set(current);
    assert.equal(calls, 0);
    assert.equal(ui["maintenance-panel"].hidden, false);
    assert.equal(ui["create-session"].hidden, true);
    assert.equal(ui["session-title"].value, "");
    ui["maintenance-refresh"].click();
    await tick();
    assert.equal(calls, 1);
    assert.match(ui["maintenance-report"].textContent, /原生客户端/);
    assert.doesNotMatch(ui["maintenance-report"].textContent, /internal path/);
    assert.deepEqual(unauthorized, []);
});

test("恢复报告凭据失效时交回连接处理，丢弃服务端错误详情", async () => {
    const { ui, set, unauthorized } = view();
    set({ readOnly: true, abort: new AbortController(), api: {
        async recovery() { throw new ApiError(401, { detail: "internal path" }); },
    } });
    ui["maintenance-refresh"].click();
    await tick();
    assert.equal(unauthorized.length, 1);
    assert.equal(unauthorized[0].status, 401);
    assert.doesNotMatch(unauthorized[0].message, /internal path/);
});

test("主库故障禁止读取尚不可用的恢复报告并中止已发请求", async () => {
    const { ui, bind, set } = view();
    let finish;
    let signal;
    let calls = 0;
    const current = { readOnly: true, abort: new AbortController(), api: {
        recovery(pendingSignal) {
            calls++;
            signal = pendingSignal;
            return new Promise(resolve => { finish = resolve; });
        },
    } };
    set(current);
    ui["maintenance-refresh"].click();
    current.primaryStorageFault = true;
    bind.update(current);
    assert.equal(signal.aborted, true);
    assert.equal(ui["maintenance-refresh"].hidden, true);
    ui["maintenance-refresh"].click();
    finish(report);
    await tick();
    assert.equal(calls, 1);
    assert.match(ui["maintenance-report"].textContent, /重启服务后/);
    assert.doesNotMatch(ui["maintenance-report"].textContent, /检查会话/);
});

test("恢复模式与连接切换会中止旧报告，避免迟到数据覆盖当前视图", async () => {
    const { ui, bind, set, unauthorized } = view();
    const finishes = [];
    const current = { readOnly: true, abort: new AbortController(), api: {
        recovery(signal) { return new Promise(resolve => finishes.push([resolve, signal])); },
    } };
    set(current);
    ui["maintenance-refresh"].click();
    current.readOnly = false;
    bind.update(current);
    assert.equal(finishes[0][1].aborted, true);
    assert.equal(ui["maintenance-panel"].hidden, true);
    assert.equal(ui["create-session"].hidden, false);
    current.readOnly = true;
    bind.update(current);
    ui["maintenance-refresh"].click();
    const replacement = { ...current, abort: new AbortController() };
    set(replacement);
    assert.equal(finishes[1][1].aborted, true);
    ui["maintenance-refresh"].click();
    finishes[2][0](report);
    await tick();
    assert.match(ui["maintenance-report"].textContent, /检查会话 4/);
    finishes[0][0]({ ...report, sessions_checked: 999 });
    finishes[1][0]({ ...report, sessions_checked: 888 });
    await tick();
    assert.match(ui["maintenance-report"].textContent, /检查会话 4/);
    assert.deepEqual(unauthorized, []);
});
