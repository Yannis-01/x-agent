// 收件箱只展示已授权投影，确认只标记通知已读。审批等业务决定仍走原入口。
import { ApiError } from "./api.mjs";
import { validSessionId } from "./session-catalog.mjs";

const POLL_MS = 5000;

export function bindNotificationInbox(ui, { getConnection, submitCommand, onUnauthorized, refreshStatus, openSession }) {
    let entry;
    const isCurrent = current => entry === current && getConnection() === current.connection
        && !current.connection.abort.signal.aborted;
    const findVisible = (current, item) => current.items.find(visible => visible.notification_id === item.notification_id
        && visible.event_id === item.event_id && visible.resource_version === item.resource_version);

    const labels = { info: "提示", warning: "警告", high: "高", critical: "严重", error: "错误", p0: "P0", p1: "P1" };
    function text(tag, value) {
        const node = ui["notifications-list"].ownerDocument.createElement(tag);
        node.textContent = value;
        return node;
    }

    function render() {
        const dialog = ui["notifications-dialog"];
        const list = ui["notifications-list"];
        if (!entry) {
            dialog.close();
            ui["notifications-show"].disabled = true;
            ui["notifications-show"].textContent = "通知";
            list.replaceChildren();
            return;
        }
        const current = entry;
        const { connection, items, pending, loading, after, next, note } = current;
        ui["notifications-show"].disabled = false;
        ui["notifications-show"].textContent = !after && items.length ? `通知 (${items.length}${next ? "+" : ""})` : "通知";
        ui["notifications-state"].textContent = note || (items.length ? "等待确认" : "没有待确认通知。");
        ui["notifications-first"].disabled = !after || loading || Boolean(pending);
        ui["notifications-next"].disabled = !next || loading || Boolean(pending);
        const rowSignature = JSON.stringify([items, pending, connection.readOnly]);
        if (current.rowSignature === rowSignature) return;
        current.rowSignature = rowSignature;
        const focusedEvent = list.ownerDocument.activeElement?.dataset?.notificationEvent;
        let focusTarget;
        const rows = items.map(item => {
            const row = text("li", "");
            const severity = labels[item.severity] ?? item.severity;
            const date = new Date(item.occurred_at).toLocaleString("zh-CN");
            row.append(text("strong", `${severity} · ${item.title}`), text("p", `${date} · ${item.suggested_action}`));
            const binding = [item.session_id, item.turn_id].filter(Boolean).join(" · ");
            if (binding) row.append(text("p", binding));
            if (validSessionId(item.session_id) && item.category !== "maintenance" && openSession) {
                const preferApproval = Boolean(item.turn_id && item.category === "approval");
                const link = text("button", preferApproval ? "前往审批" : item.turn_id ? "前往 Turn" : "前往会话");
                link.type = "button";
                link.className = "quiet";
                link.addEventListener("click", () => {
                    // 跳转只读取该通知绑定的会话，不改变通知或审批状态。
                    if (!dialog.open || !isCurrent(current)) return;
                    const visible = findVisible(current, item);
                    if (!visible || visible.session_id !== item.session_id || visible.turn_id !== item.turn_id
                        || visible.category !== item.category) return;
                    dialog.close();
                    openSession(item.session_id, { turnId: item.turn_id, preferApproval });
                });
                row.append(link);
            }
            const button = text("button", pending === item.event_id ? "正在确认…" : "确认已读");
            button.type = "button";
            button.className = "quiet";
            button.disabled = connection.readOnly || Boolean(pending);
            button.dataset.notificationEvent = item.event_id;
            if (focusedEvent === item.event_id && !button.disabled) focusTarget = button;
            button.addEventListener("click", () => void acknowledge(current, item));
            row.append(button);
            return row;
        });
        list.replaceChildren(...rows);
        focusTarget?.focus();
    }

    function failure(current, error) {
        if (!isCurrent(current) || error?.name === "AbortError") return;
        if (error instanceof ApiError && error.status === 401) return onUnauthorized(error);
        current.note = error instanceof ApiError && error.status === 409
            ? "通知状态已更新，请重新查看。" : "通知暂不可用，请重试。";
    }

    async function refresh(current, after = current.after) {
        if (!isCurrent(current) || current.loading || current.pending) return;
        const loading = {};
        current.loading = loading;
        const version = current.version;
        try {
            const page = await current.connection.api.notificationList(after, current.connection.abort.signal);
            if (!isCurrent(current) || current.version !== version) return;
            const observed = new Set();
            current.items = page.notifications.filter(item => !observed.has(item.event_id) && observed.add(item.event_id));
            current.after = after;
            current.next = page.next_after;
            current.note = "";
        } catch (error) {
            if (current.loading === loading) failure(current, error);
        } finally {
            if (current.loading === loading) {
                current.loading = undefined;
                if (isCurrent(current)) render();
            }
        }
    }

    async function acknowledge(current, item) {
        if (!current || !isCurrent(current) || current.connection.readOnly || current.pending
            || !findVisible(current, item)) return;
        current.pending = item.event_id;
        current.version++;
        // 先前发出的 GET 可能包含已变更的条目。允许确认后立即启动一轮新的读取。
        current.loading = undefined;
        let refreshRequired = false;
        render();
        try {
            await submitCommand(current.connection, ["notification", item.notification_id, item.event_id, item.resource_version],
                command => current.connection.api.acknowledgeNotification(item, command, current.connection.abort.signal));
            if (!isCurrent(current)) return;
            current.items = current.items.filter(visible => visible.event_id !== item.event_id);
            current.note = "";
        } catch (error) {
            if (isCurrent(current) && error instanceof ApiError && [404, 409].includes(error.status)) {
                current.items = current.items.filter(visible => visible.event_id !== item.event_id);
                refreshRequired = true;
            }
            failure(current, error);
        } finally {
            current.pending = undefined;
            if (isCurrent(current)) render();
        }
        if (refreshRequired || !current.note) await refresh(current);
    }

    async function poll(current, pollStatus) {
        const keepStatus = async () => {
            if (!pollStatus || !refreshStatus || !isCurrent(current)) return;
            try {
                await refreshStatus(current.connection);
            } catch (error) {
                if (isCurrent(current) && error instanceof ApiError && error.status === 401) onUnauthorized(error);
            }
        };
        // 对话框展开时保留所读分页，关闭后回到首页播报最新收件箱状态。
        const after = ui["notifications-dialog"].open ? current.after : null;
        await Promise.all([refresh(current, after), keepStatus()]);
        if (isCurrent(current)) current.timer = setTimeout(() => void poll(current, true), POLL_MS);
    }

    function stop() {
        clearTimeout(entry?.timer);
        entry = undefined;
        render();
    }

    ui["notifications-show"].addEventListener("click", () => {
        if (entry && isCurrent(entry) && !ui["notifications-dialog"].open) {
            ui["notifications-dialog"].showModal();
            void refresh(entry);
        }
    });
    ui["notifications-close"].addEventListener("click", () => ui["notifications-dialog"].close());
    ui["notifications-first"].addEventListener("click", () => { if (entry) void refresh(entry, null); });
    ui["notifications-next"].addEventListener("click", () => { if (entry?.next) void refresh(entry, entry.next); });
    ui["notifications-refresh"].addEventListener("click", () => { if (entry) void refresh(entry); });
    return { start(connection) {
        stop();
        entry = { connection, after: null, items: [], version: 0 };
        render();
        return poll(entry, false);
    }, stop, refreshAvailability: render };
}
