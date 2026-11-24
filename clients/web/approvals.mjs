// 只显示服务端当前会话所属的运行时审批，操作回执由会话后续事件推进。
import { ApiError } from "./api.mjs";

const actions = {
    approved: ["approval-allow", "批准执行"],
    denied: ["approval-deny", "拒绝"],
    cancelled: ["approval-cancel", "取消审批"],
};
const safeFields = ["turn", "operation", "plugin", "risk", "permissions", "digest", "expiry"];

export function bindRuntimeApproval(ui, { getSelection, canWrite, submitCommand, onUnauthorized }) {
    let entry;

    function clear() {
        entry = undefined;
        render();
    }

    function staleApproval(projection, approval) {
        const known = approval && projection.turns.get(approval.turn_id);
        return known && (known.state_version > approval.turn_state_version
            || (known.state_version === approval.turn_state_version && known.state !== "WaitingApproval"));
    }

    function render() {
        const approval = entry?.approval;
        const note = entry?.note ?? "";
        ui["approval-card"].hidden = !approval && !note;
        ui["approval-status"].textContent = note;
        ui["approval-status"].hidden = !note;
        ui["approval-details"].hidden = !approval;
        ui["approval-refresh"].hidden = !entry?.refresh;
        ui["approval-actions"].hidden = !approval || entry.done;
        if (!approval) {
            for (const field of safeFields) ui[`approval-${field}`].textContent = "";
            return;
        }
        ui["approval-turn"].textContent = `${approval.turn_id} · 版本 ${approval.turn_state_version}`;
        ui["approval-operation"].textContent = `${approval.action} · ${approval.capability}`;
        ui["approval-plugin"].textContent = `${approval.plugin_id} · ${approval.plugin_version}`;
        ui["approval-risk"].textContent = approval.risk === "critical" ? "严重" : "高";
        ui["approval-permissions"].textContent = approval.permissions.join("、") || "无";
        ui["approval-digest"].textContent = approval.parameter_digest;
        ui["approval-expiry"].textContent = new Date(approval.expires_at * 1000).toLocaleString("zh-CN");
        for (const [decision, [id, title]] of Object.entries(actions)) {
            const chosen = entry.decision === decision;
            ui[id].disabled = !canWrite(entry.current) || entry.busy === true || Boolean(entry.decision && !chosen);
            ui[id].textContent = chosen ? `重试${title}` : title;
        }
    }

    async function observe(current, force = false) {
        if (getSelection() !== current || !current.projection.snapshot) return;
        const { projection } = current;
        const waiting = Array.from(projection.turns.values()).find(turn => turn.state === "WaitingApproval");
        const marker = JSON.stringify([projection.snapshot.last_sequence, projection.approvalSequence,
            waiting?.turn_id, waiting?.state_version]);
        if (!force && entry?.current === current && entry.marker === marker) {
            render();
            return;
        }
        const preserving = entry?.current === current && entry.approval && entry.decision
            && !staleApproval(projection, entry.approval);
        const binding = preserving ? entry : { current, note: waiting ? "正在读取审批…" : "" };
        const request = {};
        binding.marker = marker;
        binding.request = request;
        entry = binding;
        render();
        try {
            const approval = await current.connection.api.pendingApproval(projection.sessionId, current.abort.signal);
            if (entry !== binding || binding.request !== request || getSelection() !== current) return;
            const active = staleApproval(projection, approval) ? null : approval;
            // 同一等待版本仍有效时保留已发送的决定，防止后续事实刷新解锁其他按钮。
            if (preserving && active?.approval_id === binding.approval?.approval_id
                && active?.turn_state_version === binding.approval?.turn_state_version) return;
            entry = { current, marker, approval: active, note: !active && waiting ? "当前没有可处理的审批。" : "" };
        } catch (error) {
            if (entry !== binding || binding.request !== request || getSelection() !== current || error?.name === "AbortError") return;
            if (error instanceof ApiError && error.status === 401) {
                onUnauthorized(error);
                return;
            }
            if (preserving) return;
            if (waiting || !(error instanceof ApiError && error.status === 404)) {
                binding.note = "审批详情暂不可用。";
                binding.refresh = true;
            } else {
                binding.note = "";
            }
        }
        if (entry?.current === current && getSelection() === current) render();
    }

    async function respond(decision) {
        const binding = entry;
        const approval = binding?.approval;
        const current = binding?.current;
        if (!approval || binding.busy || binding.done || getSelection() !== current || !canWrite(current)
            || (binding.decision && decision !== binding.decision)) return;
        if (!binding.decision && Date.now() >= approval.expires_at * 1000) {
            binding.approval = null;
            binding.note = "审批已过期，请刷新。";
            binding.refresh = true;
            render();
            return;
        }
        binding.decision = decision;
        binding.busy = true;
        binding.note = "正在提交审批决定…";
        render();
        try {
            await submitCommand(current, ["approval", approval.approval_id, approval.turn_state_version, decision],
                id => current.connection.api.respondApproval(approval, decision, id, current.abort.signal));
            if (entry !== binding || getSelection() !== current) return;
            binding.done = true;
            binding.note = "已提交审批决定，等待会话状态更新。";
        } catch (error) {
            if (entry !== binding || getSelection() !== current || error?.name === "AbortError") return;
            if (error instanceof ApiError && error.status === 401) {
                onUnauthorized(error);
                return;
            }
            if (error instanceof ApiError && error.status === 503 && error.explicitlyNonRetryable) {
                // 无法证明写入结果时，只允许重新读取事实，不能继续提交旧决定。
                binding.approval = null;
                binding.refresh = true;
                binding.note = "审批结果待核对，请刷新审批状态。";
            } else if (error instanceof ApiError && error.status < 500 && !error.retryable) {
                binding.approval = null;
                binding.refresh = true;
                binding.note = "审批状态或权限已变化，请刷新。";
            } else {
                // 连接中断时沿用同一决定和幂等身份，避免无意提交不同决定。
                binding.note = "暂未收到审批回执，可以重试原决定。";
            }
        } finally {
            if (entry === binding) {
                binding.busy = false;
                render();
            }
        }
    }

    for (const [decision, [id]] of Object.entries(actions)) {
        ui[id].addEventListener("click", () => void respond(decision));
    }
    ui["approval-refresh"].addEventListener("click", () => {
        if (entry && !entry.busy) void observe(entry.current, true);
    });
    return { clear, observe, focus(current, turnId) {
        if (getSelection() !== current || entry?.current !== current
            || !entry.approval || entry.approval.turn_id !== turnId || entry.done) return false;
        ui["approval-title"].focus();
        return true;
    } };
}
