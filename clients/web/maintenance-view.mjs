import { ApiError } from "./api.mjs";

const blocked = "当前凭据无法读取恢复报告。请使用原生客户端查看维护状态。";
const unavailable = "暂时无法读取恢复报告。请重试或使用原生客户端检查。";

export function bindMaintenanceView(ui, { getConnection, onUnauthorized }) {
    const panel = ui["maintenance-panel"];
    const result = ui["maintenance-report"];
    const refresh = ui["maintenance-refresh"];
    let connection;
    let primaryFault = false;
    let request;
    const active = current => current?.readOnly === true && current === getConnection()
        && !current.abort.signal.aborted;
    const canRead = current => active(current) && current.primaryStorageFault !== true;

    function update(current) {
        const maintenance = active(current);
        ui["create-session"].hidden = current?.readOnly !== false;
        panel.hidden = !maintenance;
        const next = maintenance ? current : undefined;
        const nextPrimaryFault = next?.primaryStorageFault === true;
        refresh.hidden = nextPrimaryFault;
        if (connection === next && primaryFault === nextPrimaryFault) return;
        // 恢复扫描按需触发。离开维护或切换连接时，取消旧视图的读取。
        request?.abort();
        request = undefined;
        connection = next;
        primaryFault = nextPrimaryFault;
        refresh.disabled = !canRead(next);
        result.textContent = primaryFault ? "重启服务后可查看启动恢复结果。" : "";
        if (maintenance) ui["session-title"].value = "";
    }

    refresh.addEventListener("click", async () => {
        const current = connection;
        if (!canRead(current) || request) return;
        const reading = new AbortController();
        request = reading;
        refresh.disabled = true;
        result.textContent = "正在读取恢复报告…";
        const visible = () => request === reading && connection === current && canRead(current);
        try {
            const report = await current.api.recovery(reading.signal);
            if (!visible()) return;
            const state = report.state === "Ready" ? "检查通过" : "需要维护处理";
            result.textContent = `${state} · 检查会话 ${report.sessions_checked} · 异常 ${report.issues} · 可恢复 Turn ${report.recoverable_turns}`;
        } catch (error) {
            if (!visible()) return;
            if (error instanceof ApiError && error.status === 401) return onUnauthorized(new ApiError(401));
            // 只展示固定提示，避免将存储错误中的内部细节带到页面。
            result.textContent = error instanceof ApiError && error.status === 403 ? blocked : unavailable;
        } finally {
            if (visible()) {
                request = undefined;
                refresh.disabled = false;
            }
        }
    });

    return { update };
}
