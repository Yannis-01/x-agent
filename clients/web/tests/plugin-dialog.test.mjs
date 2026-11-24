import assert from "node:assert/strict";
import test from "node:test";
import { setImmediate as wait } from "node:timers/promises";
import { ApiError } from "../api.mjs";
import { bindPluginManagement } from "../plugins.mjs";

class Control extends EventTarget {
    value = "";
    disabled = false;
    hidden = true;
    open = false;
    reset() {}
    replaceChildren() {}
    close() { this.open = false; }
    showModal() { this.open = true; }
}

test("固定 Worker 显示连接和实际熔断窗口，并且只允许查询", async () => {
    const nodes = new Map();
    const ui = new Proxy({}, { get(_, id) {
        if (!nodes.has(id)) nodes.set(id, new Control());
        return nodes.get(id);
    } });
    const connection = { readOnly: false, api: {
        async pluginRuntime(id) {
            return { plugin_id: id, revision: 0, active_version: "1.0.0",
                active_package_sha256: "a".repeat(64), previous_version: null, previous_package_sha256: null,
                worker_health: { managed: false, connection: "ready", window: { state: "unhealthy",
                    breaker: "open", window_seconds: 300, samples: 2, error_rate_basis_points: 5000,
                    p95_latency_ms: 21, baseline_latency_ms: null } } };
        },
        pluginChange() { assert.fail("固定 Worker 的显示不得提交变更"); },
    } };
    const management = bindPluginManagement(ui, () => connection, error => assert.fail(error));
    management.setReady(true);
    ui["manage-plugins"].dispatchEvent(new Event("click"));
    ui["plugin-id"].value = "fixture.worker";
    ui["plugin-lookup"].dispatchEvent(new Event("submit", { cancelable: true }));
    await wait();
    assert.equal(ui["plugin-worker-health"].hidden, false);
    assert.equal(ui["plugin-worker-connection"].textContent, "固定绑定 · 已连接");
    assert.match(ui["plugin-worker-breaker"].textContent, /断路器已熔断/);
    assert.match(ui["plugin-worker-window"].textContent, /300 秒.*2 次调用.*50\.00%.*21 ms/);
    assert.equal(ui["plugin-worker-cpu"].textContent, "未知");
    assert.equal(ui["plugin-worker-rss"].textContent, "未知");
    assert.equal(ui["plugin-worker-disk"].textContent, "未知");
    assert.equal(ui["plugin-worker-active-calls"].textContent, "未知");
    assert.equal(ui["plugin-worker-failure"].textContent, "无可用故障记录");
    assert.equal(ui["plugin-worker-dependencies"].textContent, "无可用装配结果 · 外部依赖未检查");
    assert.equal(ui["plugin-upgrade-form"].hidden, true);
    assert.equal(ui["plugin-toggle-actions"].hidden, true);
    ui["plugin-upgrade-form"].dispatchEvent(new Event("submit", { cancelable: true }));
    await wait();
    assert.equal(ui["plugin-preview"].hidden, true);
});

test("Worker 卡保留真实零值和部分读数，切到 WASI 后清空前一个实例的观测", async () => {
    const nodes = new Map();
    const ui = new Proxy({}, { get(_, id) {
        if (!nodes.has(id)) nodes.set(id, new Control());
        return nodes.get(id);
    } });
    let resources = { cpu_millis: 0, resident_memory_bytes: 4_194_304, active_calls: 2 };
    let lastFault = { code: "transport_unavailable", origin: "host", observed_at_unix_seconds: 1_700_000_000 };
    let workerConnection = "ready";
    let dependencies = { state: "degraded", bound_services: 0, missing_optional_services: 2 };
    const connection = { api: {
        async pluginRuntime(id) {
            return { plugin_id: id, revision: 0, active_version: "1.0.0",
                active_package_sha256: "a".repeat(64), previous_version: null, previous_package_sha256: null,
                ...(id === "fixture.worker" ? { worker_health: {
                    managed: false, connection: workerConnection, resources, last_fault: lastFault, dependencies,
                } }
                    : { wasi_health: { managed: false, state: "unhealthy", exhausted_resource: "fuel" } }),
            };
        },
    } };
    const management = bindPluginManagement(ui, () => connection, assert.fail);
    management.setReady(true);
    ui["manage-plugins"].dispatchEvent(new Event("click"));
    const lookup = async id => {
        ui["plugin-id"].value = id;
        ui["plugin-lookup"].dispatchEvent(new Event("submit", { cancelable: true }));
        await wait();
    };
    await lookup("fixture.worker");
    assert.equal(ui["plugin-worker-health"].hidden, false);
    assert.equal(ui["plugin-worker-cpu"].textContent, "0 ms");
    assert.equal(ui["plugin-worker-rss"].textContent, "4,194,304 字节");
    assert.equal(ui["plugin-worker-disk"].textContent, "未知");
    assert.equal(ui["plugin-worker-active-calls"].textContent, "2");
    assert.equal(ui["plugin-worker-dependencies"].textContent,
        "装配降级 · 已绑定服务 0 项 · 缺失可选依赖 2 项 · 外部依赖未检查");
    const when = new Date(1_700_000_000_000).toLocaleString("zh-CN", { dateStyle: "short", timeStyle: "medium" });
    assert.equal(ui["plugin-worker-failure"].textContent, `宿主观测 · 传输不可用 · ${when}`);

    resources = { disk_used_bytes: 16_384 };
    dependencies = { state: "satisfied", bound_services: 3, missing_optional_services: 0 };
    await lookup("fixture.worker");
    assert.equal(ui["plugin-worker-disk"].textContent, "16,384 字节");
    assert.equal(ui["plugin-worker-cpu"].textContent, "未知");
    assert.equal(ui["plugin-worker-rss"].textContent, "未知");
    assert.equal(ui["plugin-worker-dependencies"].textContent,
        "装配就绪 · 已绑定服务 3 项 · 缺失可选依赖 0 项 · 外部依赖未检查");
    workerConnection = "unavailable";
    resources = undefined;
    dependencies = undefined;
    await lookup("fixture.worker");
    assert.equal(ui["plugin-worker-failure"].textContent, `宿主观测 · 传输不可用 · ${when}`);
    assert.equal(ui["plugin-worker-dependencies"].textContent, "无可用装配结果 · 外部依赖未检查");
    lastFault = undefined;
    await lookup("fixture.worker");
    assert.equal(ui["plugin-worker-failure"].textContent, "无可用故障记录");
    await lookup("fixture.wasi");
    assert.equal(ui["plugin-worker-health"].hidden, true);
    for (const suffix of ["cpu", "rss", "disk", "active-calls", "failure", "dependencies"]) {
        assert.equal(ui[`plugin-worker-${suffix}`].textContent, "");
    }
    assert.equal(ui["plugin-wasi-health"].hidden, false);
    assert.equal(ui["plugin-wasi-resource"].textContent, "指令预算");
});

test("固定 WASI 显示资源超限的实测原因并隐藏治理操作", async () => {
    const nodes = new Map();
    const ui = new Proxy({}, { get(_, id) {
        if (!nodes.has(id)) nodes.set(id, new Control());
        return nodes.get(id);
    } });
    const connection = { readOnly: false, api: {
        async pluginRuntime(id) {
            return { plugin_id: id, revision: 0, active_version: "1.0.0",
                active_package_sha256: "b".repeat(64), previous_version: null, previous_package_sha256: null,
                wasi_health: { managed: false, state: "unhealthy", exhausted_resource: "memory" } };
        },
        pluginChange() { assert.fail("固定 WASI 只允许读取状态"); },
    } };
    const management = bindPluginManagement(ui, () => connection, error => assert.fail(error));
    management.setReady(true);
    ui["manage-plugins"].dispatchEvent(new Event("click"));
    ui["plugin-id"].value = "fixture.wasi";
    ui["plugin-lookup"].dispatchEvent(new Event("submit", { cancelable: true }));
    await wait();
    assert.equal(ui["plugin-wasi-health"].hidden, false);
    assert.equal(ui["plugin-wasi-state"].textContent, "固定绑定 · 已封存");
    assert.equal(ui["plugin-wasi-resource"].textContent, "内存");
    assert.equal(ui["plugin-worker-health"].hidden, true);
    assert.equal(ui["plugin-upgrade-form"].hidden, true);
    assert.equal(ui["plugin-toggle-actions"].hidden, true);
    ui["plugin-disable"].dispatchEvent(new Event("click"));
    await wait();
    assert.equal(ui["plugin-preview"].hidden, true);
});

test("插件对话框拒绝旧修订，等待确认，在网络错误后安全重读原回执", async () => {
    const nodes = new Map();
    const ui = new Proxy({}, {
        get(_, id) {
            if (!nodes.has(id)) nodes.set(id, new Control());
            return nodes.get(id);
        },
    });
    const actions = [];
    const digest = "a".repeat(64);
    const challenge = "b".repeat(64);
    const pluginId = "fixture.worker";
    let state = {
        plugin_id: pluginId, revision: 7, active_version: "1.0.0",
        active_package_sha256: "c".repeat(64), previous_version: null, previous_package_sha256: null,
    };
    const failures = [new TypeError("本地连接中断")];
    const api = {
        async pluginRuntime(id) {
            if (id !== pluginId) throw new ApiError(404, { detail: "无可治理路由" });
            return { ...state };
        },
        async pluginChange(id, action, { signal, ...input }) {
            assert.ok(signal instanceof AbortSignal);
            assert.equal(id, pluginId);
            actions.push({ action, ...input });
            if (input.token === undefined) {
                return { confirmation_token: challenge, expires_at_unix_seconds: 4_102_444_800,
                    requires_state_migration: input.targetVersion === "2.0.0" };
            }
            if (failures.length) throw failures.shift();
            state = {
                ...state, revision: state.revision + 1,
                previous_version: state.active_version, previous_package_sha256: state.active_package_sha256,
                active_version: input.targetVersion, active_package_sha256: input.packageSha256,
            };
            return state;
        },
    };
    const connection = { api, readOnly: false };
    const management = bindPluginManagement(ui, () => connection, error => assert.fail(error));
    const trigger = async (id, type = "click") => {
        const control = ui[id];
        if (!control.disabled) control.dispatchEvent(new Event(type, { cancelable: true }));
        await wait();
    };
    management.setReady(true);
    await trigger("manage-plugins");
    assert.equal(ui["plugin-dialog"].open, true);
    ui["plugin-id"].value = "not-manageable";
    await trigger("plugin-lookup", "submit");
    assert.equal(ui["plugin-runtime"].hidden, true);
    assert.equal(ui["plugin-notice"].textContent, "无可治理路由");
    ui["plugin-id"].value = pluginId;
    await trigger("plugin-lookup", "submit");
    assert.equal(ui["plugin-runtime-revision"].textContent, 7);
    ui["plugin-target-version"].value = "2.0.0";
    ui["plugin-target-digest"].value = digest;
    state.revision++;
    await trigger("plugin-upgrade-form", "submit");
    assert.equal(ui["plugin-runtime-revision"].textContent, 8);
    assert.match(ui["plugin-notice"].textContent, /修订已更新/);
    assert.equal(actions.length, 0);

    await trigger("plugin-upgrade-form", "submit");
    assert.equal(ui["plugin-preview"].hidden, false);
    assert.equal(ui["plugin-preview-migration"].hidden, false);
    assert.equal(actions.length, 1);
    await trigger("plugin-preview-cancel");
    assert.equal(actions.length, 1);
    assert.equal(ui["plugin-preview"].hidden, true);

    await trigger("plugin-upgrade-form", "submit");
    assert.notDeepEqual(actions[0].command, actions[1].command);
    await trigger("plugin-confirm");
    assert.equal(ui["plugin-notice"].textContent, "本地连接中断");
    assert.equal(ui["plugin-confirm"].textContent, "重试确认");
    await trigger("plugin-confirm");
    assert.deepEqual(actions[2], { ...actions[1], token: challenge });
    assert.deepEqual(actions[3], actions[2]);
    assert.equal(ui["plugin-runtime-revision"].textContent, 9);
    assert.equal(ui["plugin-notice"].textContent, "已升级，当前修订 9。");

    failures.push(
        new ApiError(503, { retryable: true, detail: "候选暂时不可用" }),
        new ApiError(503, { detail: "服务不可用" }),
        new ApiError(503, { retryable: false, detail: "候选启动已失败" }),
    );
    ui["plugin-target-version"].value = "3.0.0";
    await trigger("plugin-upgrade-form", "submit");
    assert.equal(ui["plugin-preview-migration"].hidden, true);
    const attempted = { ...actions.at(-1), token: challenge };
    for (const message of ["候选暂时不可用", "服务不可用"]) {
        await trigger("plugin-confirm");
        assert.deepEqual(actions.at(-1), attempted);
        assert.equal(ui["plugin-preview"].hidden, false);
        assert.equal(ui["plugin-notice"].textContent, message);
    }
    await trigger("plugin-confirm");
    assert.deepEqual(actions.at(-1), attempted);
    assert.equal(ui["plugin-preview"].hidden, true);
    assert.equal(ui["plugin-notice"].textContent, "候选启动已失败");
    await trigger("plugin-upgrade-form", "submit");
    assert.notDeepEqual(actions.at(-1).command, attempted.command);
    assert.equal(ui["plugin-preview"].hidden, false);

    management.setReady(false);
    assert.equal(ui["plugin-dialog"].open, false);
    assert.equal(ui["manage-plugins"].disabled, true);
});
