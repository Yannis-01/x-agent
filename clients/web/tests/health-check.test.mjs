import assert from "node:assert/strict";
import test from "node:test";
import { setImmediate as wait } from "node:timers/promises";
import { ApiClient } from "../api.mjs";
import { bindManualHealth } from "../health-check.mjs";

const report = { process: "healthy", cordis: "healthy", sqlite: "healthy", external_dependencies: "not_checked",
    plugins_truncated: false, plugins: [{ plugin_id: "test.worker", version: "1.0.0", source: "probe", status: "timed_out" }] };
const fault = { code: "health_timeout", origin: "host", observed_at_unix_seconds: 1_700_000_000 };
const dependencies = { state: "degraded", bound_services: 1, missing_optional_services: 2 };

test("健康检查固定为同源 POST 并携带设备 CSRF，拒绝重复或无效的组件报告", async () => {
    let answer = report;
    const api = await ApiClient.redeem("device", "a".repeat(64), undefined, async (url, options) => {
        if (url.endsWith("/browser/redeem")) {
            return Response.json({ token: "b".repeat(64), csrf_token: "c".repeat(64), expires_at: 2_000_000_000 });
        }
        assert.equal(url, "/api/v1/status/health-check");
        assert.equal(options.method, "POST");
        assert.equal(options.mode, "same-origin");
        assert.equal(options.headers.get("X-CodeAgent-CSRF"), "c".repeat(64));
        assert.deepEqual(JSON.parse(options.body), {});
        return Response.json(answer);
    });
    assert.deepEqual(await api.manualHealth(), report);
    for (const state of ["healthy", "unavailable", "timed_out"]) {
        answer = { ...report, model_dependency: state };
        assert.deepEqual(await api.manualHealth(), answer);
    }
    for (const state of [null, "not_checked", "not_selected", "degraded", "custom status"]) {
        answer = { ...report, model_dependency: state };
        await assert.rejects(api.manualHealth(), /无效/);
    }
    answer = { ...report, external_dependencies: "healthy" };
    await assert.rejects(api.manualHealth(), /无效/);
    answer = { ...report, plugins: [{ ...report.plugins[0], last_fault: fault, dependencies }] };
    assert.deepEqual(await api.manualHealth(), answer);
    answer = { ...report, plugins: [{ ...report.plugins[0],
        last_fault: { ...fault, future_observation: "C:\\private" },
        dependencies: { ...dependencies, future_diagnostic: "must not render" },
    }] };
    assert.equal((await api.manualHealth()).plugins[0].last_fault.code, fault.code);
    for (const plugin of [
        { ...report.plugins[0], version: null, last_fault: fault },
        { ...report.plugins[0], status: "not_checked", last_fault: fault },
        { ...report.plugins[0], status: "not_selected", last_fault: fault },
        { ...report.plugins[0], version: null, dependencies },
        { ...report.plugins[0], status: "not_checked", dependencies },
        { ...report.plugins[0], status: "not_selected", dependencies },
        { ...report.plugins[0], status: "healthy", dependencies },
        { ...report.plugins[0], dependencies: { ...dependencies, missing_optional_services: 0 } },
    ]) {
        answer = { ...report, plugins: [plugin] };
        await assert.rejects(api.manualHealth(), /无效/);
    }
    answer = { ...report, plugins: [report.plugins[0], report.plugins[0]] };
    await assert.rejects(api.manualHealth(), /无效/);
});

test("健康面板兼容旧报告并显示模型依赖结果，维护和断开取消在途检查", async () => {
    let click;
    const button = { addEventListener(_name, listener) { click = listener; } };
    const result = {};
    const list = {
        children: [],
        ownerDocument: { createElement() { return {}; } },
        replaceChildren(...children) { this.children = children; },
    };
    let finish;
    let pendingSignal;
    let fetches = 0;
    let current = { abort: new AbortController(), api: { manualHealth(signal) {
        fetches++;
        pendingSignal = signal;
        return new Promise(resolve => { finish = resolve; });
    } } };
    const ui = { "manual-health-check": button, "manual-health-result": result, "manual-health-plugins": list };
    const health = bindManualHealth(ui, { getConnection: () => current, onUnauthorized() { assert.fail("unexpected unauthorized"); } });
    health.setAvailable(true);
    click();
    click();
    assert.equal(fetches, 1);
    assert.equal(button.disabled, true);
    health.setAvailable(false);
    assert.equal(pendingSignal.aborted, true);
    assert.equal(button.hidden, true);
    assert.equal(result.hidden, true);
    finish(report);
    await wait();
    assert.equal(result.textContent, "");
    assert.deepEqual(list.children, []);

    let modelState;
    current = { abort: new AbortController(), api: { async manualHealth() {
        return { ...report, model_dependency: modelState, plugins: [{ ...report.plugins[0],
            last_fault: { ...fault, future_observation: "C:\\private" },
            dependencies: { ...dependencies, future_diagnostic: "must not render" },
        }] };
    } } };
    health.setAvailable(true);
    click();
    await wait();
    assert.match(result.textContent, /SQLite 正常/);
    assert.match(result.textContent, /外部依赖 未检查/);
    assert.doesNotMatch(result.textContent, /模型依赖/);
    assert.match(list.children[0].textContent, /test\.worker.*本次探测.*超时/);
    assert.match(list.children[0].textContent, /最近故障 宿主观测 · 健康探测超时/);
    assert.match(list.children[0].textContent, /装配降级 · 已绑定服务 1 项 · 缺失可选依赖 2 项/);
    assert.doesNotMatch(list.children[0].textContent, /private|must not render/);
    for (const [state, label] of [["healthy", "正常"], ["unavailable", "不可用"], ["timed_out", "超时"]]) {
        modelState = state;
        click();
        await wait();
        assert.ok(result.textContent.includes(`模型依赖 ${label}`));
        assert.doesNotMatch(result.textContent, /外部依赖 未检查/);
    }
    current.abort.abort();
    health.setAvailable(false);
    assert.equal(result.hidden, true);
});
