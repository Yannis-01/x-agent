// 展示来自状态接口的汇总值。缺少样本时隐藏对应行，避免伪造零值。
const count = value => Number.isSafeInteger(value) && value >= 0;
// 同版新增的可选字段不影响旧客户端，只校验当前模板需要的自有字段。
const hasFields = (value, fields) => value !== null && typeof value === "object" && !Array.isArray(value)
    && fields.every(field => Object.hasOwn(value, field));
const workerFaultLabels = {
    host: {
        invalid_reply: "返回格式无效", invocation_timeout: "调用超时", health_timeout: "健康探测超时",
        transport_unavailable: "传输不可用", host_adapter_failed: "宿主适配失败",
    },
    guest: {
        invocation_failed: "调用失败", health_degraded: "健康降级", health_unavailable: "健康不可用",
    },
};

export function validWorkerFault(fault) {
    return hasFields(fault, ["origin", "code", "observed_at_unix_seconds"])
        && typeof fault.origin === "string" && Object.hasOwn(workerFaultLabels, fault.origin)
        && typeof fault.code === "string" && Object.hasOwn(workerFaultLabels[fault.origin], fault.code)
        && count(fault.observed_at_unix_seconds) && fault.observed_at_unix_seconds <= 8_640_000_000_000;
}

export function describeWorkerFault(fault) {
    if (!validWorkerFault(fault)) return;
    // 标签来自固定分类，界面只输出分类、来源和宿主记录的时间。
    const origin = fault.origin === "host" ? "宿主观测" : "Worker 报告";
    const kind = workerFaultLabels[fault.origin][fault.code];
    const at = new Date(fault.observed_at_unix_seconds * 1_000)
        .toLocaleString("zh-CN", { dateStyle: "short", timeStyle: "medium" });
    return `${origin} · ${kind} · ${at}`;
}

export function validWorkerDependencies(value) {
    if (!hasFields(value, ["state", "bound_services", "missing_optional_services"])) return false;
    const { state, bound_services, missing_optional_services } = value;
    return [bound_services, missing_optional_services].every(reading => count(reading) && reading <= 0xffff_ffff)
        && ((state === "satisfied" && missing_optional_services === 0)
            || (state === "degraded" && missing_optional_services > 0));
}

export function describeWorkerDependencies(value) {
    if (!validWorkerDependencies(value)) return;
    // 这里是宿主装配结果，网络等外部依赖由独立的状态项说明。
    const state = value.state === "satisfied" ? "装配就绪" : "装配降级";
    const bound = value.bound_services.toLocaleString("zh-CN");
    const missing = value.missing_optional_services.toLocaleString("zh-CN");
    return `${state} · 已绑定服务 ${bound} 项 · 缺失可选依赖 ${missing} 项`;
}

const deliveryTransports = {
    sse: "SSE", native_websocket: "原生 WebSocket", browser_websocket: "浏览器 WebSocket",
};
const deliveryFields = ["active_connections", "sampled_connections", "pending_durable_events", "max_pending_durable_events"];

function validEventDelivery(value) {
    const transports = Object.keys(deliveryTransports);
    return hasFields(value, transports) && transports.every(transport => {
        const sample = value[transport];
        if (!hasFields(sample, deliveryFields) || !deliveryFields.every(field => count(sample[field]))) return false;
        const { active_connections, sampled_connections, pending_durable_events, max_pending_durable_events } = sample;
        // 总量与单连接最大值只覆盖有读数的活跃连接。
        return sampled_connections <= active_connections && max_pending_durable_events <= pending_durable_events
            && pending_durable_events <= max_pending_durable_events * sampled_connections;
    });
}

function describeEventDelivery(value) {
    const samples = Object.entries(deliveryTransports).map(([transport, label]) => {
        const { active_connections, sampled_connections, pending_durable_events, max_pending_durable_events } = value[transport];
        if (active_connections === 0) return `${label} 无活跃连接`;
        const coverage = `${sampled_connections}/${active_connections} 条连接`;
        if (sampled_connections === 0) return `${label} 积压未采样（${coverage}）`;
        return `${label} ${pending_durable_events} 条，单连接最多 ${max_pending_durable_events} 条（已观测 ${coverage}）`;
    });
    return `服务端待投递事件（独立于客户端确认） · ${samples.join(" · ")}`;
}

export function validObservations(value) {
    if (value === undefined) return true;
    const cordis = value?.cordis;
    if (!cordis || ![cordis.active_fibers, cordis.pending_fibers,
        cordis.transitioning_fibers, cordis.unavailable_fibers].every(count)) return false;
    const { activity, sqlite, event_delivery } = value;
    return (activity === undefined || (activity && count(activity.active_turns) && count(activity.queued_turns)))
        && (sqlite === undefined || (sqlite && count(sqlite.allocated_bytes) && count(sqlite.reusable_bytes)
            && sqlite.reusable_bytes <= sqlite.allocated_bytes))
        && (event_delivery === undefined || validEventDelivery(event_delivery));
}

export function renderObservations(ui, value) {
    const cordis = value?.cordis;
    show(ui["cordis-summary"], cordis && `Cordis Fiber 活动 ${cordis.active_fibers} · 等待依赖 ${cordis.pending_fibers} · 切换中 ${cordis.transitioning_fibers} · 不可用 ${cordis.unavailable_fibers}`);
    const activity = value?.activity;
    show(ui["activity-summary"], activity && `全局活动 Turn ${activity.active_turns} · 等待队列 ${activity.queued_turns}`);
    const delivery = value?.event_delivery;
    show(ui["event-delivery-summary"], delivery && describeEventDelivery(delivery));
    const sqlite = value?.sqlite;
    const used = sqlite ? sqlite.allocated_bytes - sqlite.reusable_bytes : 0;
    show(ui["sqlite-summary"], sqlite && `SQLite 逻辑页已用 ${used.toLocaleString("zh-CN")} / 已分配 ${sqlite.allocated_bytes.toLocaleString("zh-CN")} 字节`);
}

export function renderBackupOperations(ui, status) {
    const days = status?.backup_retention_days;
    show(ui["backup-retention"], count(days) && days > 0
        ? `自动备份与 WAL 常规保留 ${days} 天 · 手动备份由操作者保留`
        : undefined);
    const timing = status?.last_backup_recovery;
    const seconds = timing?.completed_at_unix_seconds;
    const date = count(seconds) && seconds > 0 ? new Date(seconds * 1_000) : null;
    const measured = timing?.reached === "read_only_maintenance"
        && count(timing.duration_millis) && date && !Number.isNaN(date.getTime());
    show(ui["backup-recovery"], measured
        ? `最近一次备份恢复 ${timing.duration_millis.toLocaleString("zh-CN")} 毫秒（到达只读维护） · ${date.toLocaleString("zh-CN", { dateStyle: "medium", timeStyle: "short" })}`
        : undefined);
}

function show(node, text) {
    node.hidden = text === undefined;
    node.textContent = text ?? "";
}
