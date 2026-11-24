// 手动检查属于当前已认证连接。维护、断开和连接切换使在途结果失效。
import { describeWorkerDependencies, describeWorkerFault, validWorkerDependencies, validWorkerFault } from "./status-observation.mjs";

const labels = Object.freeze({
    healthy: "正常", degraded: "降级", unavailable: "不可用", timed_out: "超时",
    not_selected: "未选中", not_checked: "未检查",
});
const modelDependencyStates = new Set(["healthy", "unavailable", "timed_out"]);
const visibleText = value => typeof value === "string" && value.length <= 256
    && Boolean(value.trim()) && !/[\u0000-\u001f\u007f-\u009f]/.test(value);

export function validManualHealth(report) {
    const plugins = report?.plugins;
    if (!Array.isArray(plugins) || plugins.length > 32 || typeof report.plugins_truncated !== "boolean"
        || report.process !== "healthy" || report.external_dependencies !== "not_checked"
        || (report.model_dependency !== undefined && !modelDependencyStates.has(report.model_dependency))
        || ![report.cordis, report.sqlite].every(state => typeof state === "string" && Object.hasOwn(labels, state))) {
        return false;
    }
    const seen = new Set();
    return plugins.every(plugin => {
        if (!visibleText(plugin?.plugin_id) || seen.has(plugin.plugin_id)
            || !(plugin.version === null || visibleText(plugin.version))
            || !["probe", "observation"].includes(plugin.source) || typeof plugin.status !== "string"
            || !Object.hasOwn(labels, plugin.status)) return false;
        if (plugin.last_fault !== undefined && (plugin.version === null || ["not_selected", "not_checked"].includes(plugin.status)
            || !validWorkerFault(plugin.last_fault))) return false;
        if (plugin.dependencies !== undefined && (plugin.version === null || ["not_selected", "not_checked"].includes(plugin.status)
            || !validWorkerDependencies(plugin.dependencies)
            || (plugin.status === "healthy" && plugin.dependencies.state === "degraded"))) return false;
        seen.add(plugin.plugin_id);
        return true;
    });
}

export function bindManualHealth(ui, { getConnection, onUnauthorized }) {
    const button = ui["manual-health-check"];
    const result = ui["manual-health-result"];
    const list = ui["manual-health-plugins"];
    let available = false;
    let pending;

    function syncButton() {
        button.hidden = !available;
        button.disabled = !available || Boolean(pending);
    }

    function clear() {
        pending?.abort.abort();
        pending = undefined;
        result.hidden = true;
        result.textContent = "";
        list.hidden = true;
        list.replaceChildren();
    }

    function showSummary(text) {
        result.hidden = false;
        result.textContent = text;
    }

    async function check() {
        const current = getConnection();
        if (!available || !current || current.readOnly || current.abort.signal.aborted || pending) return;
        const abort = new AbortController();
        const request = { abort };
        const cancel = () => abort.abort();
        current.abort.signal.addEventListener("abort", cancel, { once: true });
        pending = request;
        syncButton();
        list.hidden = true;
        list.replaceChildren();
        showSummary("正在检查本机组件…");
        const isCurrent = () => available && pending === request && getConnection() === current && !abort.signal.aborted;
        try {
            const report = await current.api.manualHealth(abort.signal);
            if (!isCurrent()) return;
            // 旧服务只提供汇总占位，新服务单独报告已探测的模型依赖。
            const dependency = report.model_dependency === undefined
                ? `外部依赖 ${labels[report.external_dependencies]}`
                : `模型依赖 ${labels[report.model_dependency]}`;
            showSummary(`进程 ${labels[report.process]} · Cordis ${labels[report.cordis]} · SQLite ${labels[report.sqlite]} · ${dependency}`);
            const nodes = report.plugins.map(plugin => {
                const item = list.ownerDocument.createElement("li");
                const source = plugin.source === "probe" ? "本次探测" : "当前观察";
                const fault = describeWorkerFault(plugin.last_fault);
                const dependencies = describeWorkerDependencies(plugin.dependencies);
                const summary = `${plugin.plugin_id}${plugin.version ? ` ${plugin.version}` : ""} · ${source} · ${labels[plugin.status]}`;
                item.textContent = [summary, fault && `最近故障 ${fault}`, dependencies].filter(Boolean).join(" · ");
                return item;
            });
            if (report.plugins_truncated) {
                const item = list.ownerDocument.createElement("li");
                item.textContent = "插件检查已达到本次上限。";
                nodes.push(item);
            }
            list.replaceChildren(...nodes);
            list.hidden = nodes.length === 0;
        } catch (error) {
            if (!isCurrent()) return;
            if (error?.status === 401) onUnauthorized(error);
            else showSummary("本机健康检查暂不可用。");
        } finally {
            current.abort.signal.removeEventListener("abort", cancel);
            if (pending === request) {
                pending = undefined;
                syncButton();
            }
        }
    }

    button.addEventListener("click", () => { void check(); });
    return { setAvailable(value) {
        available = value;
        if (!available) clear();
        syncButton();
    } };
}
