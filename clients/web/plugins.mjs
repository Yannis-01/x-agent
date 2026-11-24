// 只管理服务端公开的签名插件路由。确认凭证与连接一起保存在页面内存。
import { ApiError, newCommand } from "./api.mjs";
import { bindPluginInventory } from "./plugin-inventory.mjs";
import { describeWorkerDependencies, describeWorkerFault } from "./status-observation.mjs";

const labels = { upgrade: "升级", rollback: "回滚", disable: "停用" };
const connections = { ready: "已连接", unavailable: "连接不可用", not_selected: "未选用实例" };
const breakers = { closed: "闭合", open: "已熔断", half_open: "半开探测" };
const healthStates = { healthy: "健康", degraded: "降级", unhealthy: "异常" };
const wasiStates = { ready: "已装载", unhealthy: "已封存", not_selected: "未选用实例", unavailable: "实例不可用" };
const wasiResources = { fuel: "指令预算", memory: "内存", table: "表元素", message_bytes: "消息字节数", deadline: "执行时限" };

function fixedBinding(runtime) {
    return runtime?.worker_health?.managed === false || runtime?.wasi_health?.managed === false;
}

function renderWasiHealth(ui, health) {
    ui["plugin-wasi-health"].hidden = !health;
    if (!health) return;
    ui["plugin-wasi-state"].textContent = `${health.managed ? "在线管理" : "固定绑定"} · ${wasiStates[health.state]}`;
    ui["plugin-wasi-resource"].textContent = wasiResources[health.exhausted_resource] ?? "无";
}

export function bindPluginManagement(ui, getConnection, onUnauthorized) {
    let dialogState;
    const active = current => Boolean(current && dialogState === current && getConnection() === current.connection
        && !current.connection.readOnly && !current.abort.signal.aborted);
    const inventory = bindPluginInventory(ui, { isActive: active, onUnauthorized, inspect(entry) {
        ui["plugin-id"].value = entry.pluginId;
        lookup(entry.pluginId, entry);
    } });

    function reset() {
        dialogState?.abort.abort();
        dialogState = undefined;
        inventory.reset();
        ui["plugin-dialog"].close();
        ui["plugin-lookup"].reset();
        ui["plugin-upgrade-form"].reset();
        ui["plugin-notice"].textContent = "";
        ui["plugin-notice"].hidden = true;
        render();
    }

    function render() {
        const runtime = dialogState?.runtime;
        const draft = dialogState?.draft;
        const busy = dialogState?.busy === true;
        const fixed = fixedBinding(runtime);
        inventory.render();
        ui["plugin-lookup"].hidden = Boolean(draft);
        ui["plugin-id"].disabled = busy;
        ui["plugin-lookup-submit"].disabled = busy;
        ui["plugin-runtime"].hidden = !runtime || Boolean(draft);
        ui["plugin-upgrade-form"].hidden = Boolean(draft) || fixed;
        ui["plugin-toggle-actions"].hidden = fixed;
        ui["plugin-upgrade"].disabled = busy || fixed;
        ui["plugin-target-version"].disabled = busy;
        ui["plugin-target-digest"].disabled = busy;
        ui["plugin-rollback"].disabled = busy || fixed || !runtime?.previous_version;
        ui["plugin-disable"].disabled = busy || fixed || !runtime?.active_version;
        ui["plugin-preview"].hidden = !draft;
        ui["plugin-preview-migration"].hidden = !draft?.requiresMigration;
        ui["plugin-confirm"].disabled = busy;
        ui["plugin-preview-cancel"].disabled = busy;
        ui["plugin-confirm"].textContent = draft?.attempted ? "重试确认" : "确认操作";
        if (runtime) {
            ui["plugin-runtime-id"].textContent = runtime.plugin_id;
            ui["plugin-runtime-revision"].textContent = runtime.revision;
            ui["plugin-runtime-active"].textContent = describe(runtime.active_version, runtime.active_package_sha256);
            ui["plugin-runtime-previous"].textContent = describe(runtime.previous_version, runtime.previous_package_sha256);
        }
        renderWorkerHealth(runtime?.worker_health);
        renderWasiHealth(ui, runtime?.wasi_health);
        if (draft) {
            const { expectedRevision, targetVersion, packageSha256 } = draft.options;
            ui["plugin-preview-title"].textContent = `确认${labels[draft.action]} ${draft.pluginId}？`;
            ui["plugin-preview-change"].textContent = `修订 ${expectedRevision} · 当前版本 ${runtime.active_version ?? "已停用"} · 目标版本 ${targetVersion}`;
            ui["plugin-preview-digest"].textContent = packageSha256;
        }
    }

    function renderWorkerHealth(health) {
        ui["plugin-worker-health"].hidden = !health;
        const { cpu_millis, resident_memory_bytes, disk_used_bytes, active_calls } = health?.resources ?? {};
        // 样本缺失显示未知，不能把实测的零值当成没有数据。
        const reading = (value, unit = "") => !health ? "" : value === undefined
            ? "未知" : `${value.toLocaleString("zh-CN")}${unit}`;
        ui["plugin-worker-cpu"].textContent = reading(cpu_millis, " ms");
        ui["plugin-worker-rss"].textContent = reading(resident_memory_bytes, " 字节");
        ui["plugin-worker-disk"].textContent = reading(disk_used_bytes, " 字节");
        ui["plugin-worker-active-calls"].textContent = reading(active_calls);
        ui["plugin-worker-failure"].textContent = health ? describeWorkerFault(health.last_fault) ?? "无可用故障记录" : "";
        ui["plugin-worker-dependencies"].textContent = health
            ? `${describeWorkerDependencies(health.dependencies) ?? "无可用装配结果"} · 外部依赖未检查` : "";
        if (!health) return;
        ui["plugin-worker-connection"].textContent = `${health.managed ? "在线管理" : "固定绑定"} · ${connections[health.connection]}`;
        const window = health.window;
        ui["plugin-worker-breaker"].textContent = window
            ? `${healthStates[window.state]} · 断路器${breakers[window.breaker]}` : "暂无调用健康数据";
        const baseline = window?.baseline_latency_ms == null ? "未建立" : `${window.baseline_latency_ms} ms`;
        ui["plugin-worker-window"].textContent = window
            ? `${window.window_seconds} 秒 · ${window.samples} 次调用 · 错误率 ${(window.error_rate_basis_points / 100).toFixed(2)}% · P95 ${window.p95_latency_ms} ms · 基线 ${baseline}` : "无可用采样窗口";
    }

    function describe(version, digest) {
        return version ? `${version} · ${digest}` : "无";
    }

    function notify(message) {
        ui["plugin-notice"].textContent = message;
        ui["plugin-notice"].hidden = !message;
    }

    async function run(task) {
        const current = dialogState;
        if (!active(current) || current.busy) return;
        current.busy = true;
        notify("");
        render();
        try {
            await task(current, current.connection.api, current.abort.signal);
        } catch (error) {
            if (!active(current) || error?.name === "AbortError") return;
            if (error instanceof ApiError && error.status === 401) {
                onUnauthorized(error);
            } else {
                notify(error instanceof ApiError && error.status === 409
                    ? "插件修订冲突或需对账。请重新读取状态后再操作。"
                    : error?.message ?? "无法完成插件操作。");
            }
        } finally {
            if (active(current)) {
                current.busy = false;
                render();
            }
        }
    }

    ui["manage-plugins"].addEventListener("click", () => {
        const connection = getConnection();
        if (!connection?.api || connection.readOnly || dialogState) return;
        dialogState = { connection, abort: new AbortController() };
        render();
        ui["plugin-dialog"].showModal();
        inventory.open(dialogState);
    });
    ui["plugin-close"].addEventListener("click", reset);
    ui["plugin-dialog"].addEventListener("cancel", event => {
        event.preventDefault();
        reset();
    });

    ui["plugin-lookup"].addEventListener("submit", event => {
        event.preventDefault();
        lookup(ui["plugin-id"].value.trim());
    });

    function lookup(pluginId, entry) {
        void run(async (current, api, signal) => {
            if (current.draft) return;
            current.runtime = undefined;
            current.previewCommand = undefined;
            ui["plugin-target-version"].value = "";
            ui["plugin-target-digest"].value = "";
            render();
            const runtime = await api.pluginRuntime(pluginId, signal);
            if (!active(current)) return;
            current.runtime = runtime;
            // 目录只预填签名包的固定版本和摘要，写入仍要复查修订并二次确认。
            if (entry?.replaceable && !fixedBinding(runtime)
                && !inventory.isRevoked(pluginId, entry.version, entry.packageSha256)
                && (runtime.active_version !== entry.version || runtime.active_package_sha256 !== entry.packageSha256)) {
                ui["plugin-target-version"].value = entry.version;
                ui["plugin-target-digest"].value = entry.packageSha256;
            }
        });
    }

    function preview(action) {
        void run(async (current, api, signal) => {
            const expected = current.runtime;
            if (!expected || current.draft || fixedBinding(expected)) return;
            const live = await api.pluginRuntime(expected.plugin_id, signal);
            if (!active(current)) return;
            if (fixedBinding(live)) {
                current.runtime = live;
                throw new Error("此插件由启动参数固定，只能查询运行状态。");
            }
            if (["revision", "active_version", "active_package_sha256", "previous_version", "previous_package_sha256"]
                .some(key => live[key] !== expected[key])) {
                current.runtime = live;
                current.previewCommand = undefined;
                throw new Error("插件修订已更新。请检查显示的状态并重新预览。");
            }
            const targetVersion = action === "upgrade" ? ui["plugin-target-version"].value.trim()
                : action === "rollback" ? live.previous_version : live.active_version;
            const packageSha256 = action === "upgrade" ? ui["plugin-target-digest"].value.trim().toLowerCase()
                : action === "rollback" ? live.previous_package_sha256 : live.active_package_sha256;
            if (action !== "disable" && inventory.isRevoked(expected.plugin_id, targetVersion, packageSha256)) {
                throw new Error("该签名包已撤销，请选择其他版本。");
            }
            const key = JSON.stringify([action, expected.plugin_id, live.revision, targetVersion, packageSha256]);
            const command = current.previewCommand?.key === key ? current.previewCommand.command : newCommand();
            current.previewCommand = { key, command };
            const options = { expectedRevision: live.revision, targetVersion, packageSha256, command };
            const receipt = await api.pluginChange(expected.plugin_id, action, { ...options, signal });
            if (!active(current)) return;
            current.draft = {
                options, action, pluginId: expected.plugin_id, token: receipt.confirmation_token,
                expires: receipt.expires_at_unix_seconds,
                requiresMigration: receipt.requires_state_migration === true,
            };
        });
    }
    ui["plugin-upgrade-form"].addEventListener("submit", event => {
        event.preventDefault();
        preview("upgrade");
    });
    ui["plugin-rollback"].addEventListener("click", () => preview("rollback"));
    ui["plugin-disable"].addEventListener("click", () => preview("disable"));
    ui["plugin-preview-cancel"].addEventListener("click", () => {
        if (!dialogState || dialogState.busy) return;
        dialogState.draft = undefined;
        dialogState.previewCommand = undefined;
        notify("");
        render();
    });
    ui["plugin-confirm"].addEventListener("click", () => {
        void run(async (current, api, signal) => {
            const draft = current.draft;
            if (!draft) return;
            if (!draft.attempted && Date.now() >= draft.expires * 1000) {
                current.draft = undefined;
                current.previewCommand = undefined;
                throw new Error("插件确认已过期，请重新预览。");
            }
            draft.attempted = true;
            let result;
            try {
                // 确认遭遇网络错误时保留同一身份与凭证，允许重新读取幂等回执。
                result = await api.pluginChange(draft.pluginId, draft.action, {
                    ...draft.options, token: draft.token, signal,
                });
            } catch (error) {
                // 候选启动的持久拒绝与通道暂时不可用同为 503，由显式标记区分。
                if (error instanceof ApiError && !error.retryable
                    && (error.status < 500 || (error.status === 503 && error.explicitlyNonRetryable))) {
                    current.draft = undefined;
                    current.previewCommand = undefined;
                    if (error.status === 409) current.runtime = undefined;
                }
                throw error;
            }
            if (!active(current)) return;
            current.runtime = result;
            current.draft = undefined;
            current.previewCommand = undefined;
            notify(`已${labels[draft.action]}，当前修订 ${result.revision}。`);
            inventory.refresh();
        });
    });
    return { reset, setReady(ready) {
        ui["manage-plugins"].disabled = !ready;
        if (!ready && dialogState) reset();
    } };
}
