// 会话目录只使用当前连接的同源分页，不用目录摘要代替打开会话时的权限和版本校验。

const PAGE_SIZE = 25;
const encoder = new TextEncoder();
const states = { Active: "活动", Idle: "空闲", Archived: "已归档", RecoveryError: "待恢复", Recovering: "恢复中" };

export const validSessionId = value => typeof value === "string" && Boolean(value.trim())
    && value !== "." && value !== ".." && value.isWellFormed()
    && !/[\u0000-\u001f\u007f-\u009f]/.test(value);

function follows(previous, current) {
    // SQLite BINARY 使用 UTF-8 字节序，不能用 JavaScript 的 UTF-16 字符串比较。
    const left = encoder.encode(previous);
    const right = encoder.encode(current);
    for (let i = 0; i < Math.min(left.length, right.length); i++) {
        if (left[i] !== right[i]) return left[i] < right[i];
    }
    return left.length < right.length;
}

function validRetentionDeadline(value) {
    if (typeof value !== "string" || !/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d{1,9})?Z$/.test(value)) return false;
    const deadline = new Date(value);
    // JavaScript 会将部分不存在的日期进位到下个月，比较 UTC 日期和整秒以拒绝这类值。
    return Number.isFinite(deadline.getTime()) && deadline.toISOString().slice(0, 19) === value.slice(0, 19);
}

export function validateSessionPage(page, after, limit) {
    let position = after ?? "";
    const sessions = page?.sessions;
    const next = page?.next_after;
    if (!Array.isArray(sessions) || sessions.length > limit || (next !== null && !validSessionId(next))) {
        throw new Error("服务端返回了无效的会话目录。");
    }
    const result = sessions.map(entry => {
        if (!validSessionId(entry?.session_id) || !follows(position, entry.session_id)
            || !entry.workspace_id || typeof entry.workspace_id !== "string"
            || !Object.hasOwn(states, entry.state)
            || !Number.isSafeInteger(entry.state_version) || entry.state_version < 0
            || (entry.title !== null && typeof entry.title !== "string") || typeof entry.updated_at !== "string"
            || (Object.hasOwn(entry, "retention_until") && !validRetentionDeadline(entry.retention_until))) {
            throw new Error("服务端返回了无效的会话目录条目。");
        }
        position = entry.session_id;
        return { session_id: position, title: entry.title, state: entry.state, retention_until: entry.retention_until };
    });
    if (next !== null && (sessions.length !== limit || next !== position)) {
        throw new Error("会话目录游标没有正确前进。");
    }
    return { sessions: result, next_after: next };
}

export function bindSessionCatalog(ui, { getConnection, getSelection, openSession, onUnauthorized }) {
    const panel = ui["session-catalog"];
    const list = ui["catalog-entries"];
    const document = list.ownerDocument;
    const previous = ui["catalog-previous"];
    const next = ui["catalog-next"];
    const refresh = ui["catalog-refresh"];
    const status = ui["catalog-status"];
    let current;

    function active(view, request = view?.request) {
        return Boolean(view && view === current && view.connection === getConnection() && view.request === request);
    }

    function render(view) {
        const open = getSelection()?.projection.sessionId;
        previous.disabled = !view || view.busy || view.index === 0;
        next.disabled = !view || view.busy || !view.page?.next_after;
        refresh.disabled = !view;
        panel.hidden = !view;
        status.textContent = view?.message ?? "";
        list.replaceChildren(...(view?.page?.sessions ?? []).map(entry => {
            const row = document.createElement("li");
            const button = document.createElement("button");
            button.type = "button";
            button.className = "quiet catalog-entry";
            button.textContent = `${entry.title || entry.session_id} · ${states[entry.state]}`;
            button.title = entry.session_id;
            if (open === entry.session_id) button.setAttribute("aria-current", "true");
            button.addEventListener("click", () => {
                if (active(view) && view.page.sessions.includes(entry)) openSession(entry.session_id);
            });
            row.append(button);
            if (entry.retention_until) {
                const caption = document.createElement("span");
                caption.className = "catalog-retention";
                const timestamp = document.createElement("time");
                timestamp.dateTime = entry.retention_until;
                timestamp.textContent = new Date(entry.retention_until).toLocaleString("zh-CN", {
                    dateStyle: "medium", timeStyle: "short",
                });
                caption.append("会话保留截止 ", timestamp);
                row.append(caption);
            }
            return row;
        }));
    }

    function reset() {
        current?.request?.abort();
        current = undefined;
        render();
    }

    async function load(view, boundaries, index) {
        if (!active(view)) return;
        view.request?.abort();
        const request = new AbortController();
        view.request = request;
        view.busy = true;
        view.message = "正在读取会话目录…";
        render(view);
        try {
            const page = await view.connection.api.sessionCatalog(boundaries[index], PAGE_SIZE, request.signal);
            if (!active(view, request)) return;
            Object.assign(view, { page, boundaries, index, message: page.sessions.length ? "" : "暂无会话" });
        } catch (error) {
            if (!active(view, request) || request.signal.aborted) return;
            if (error?.status === 401) return onUnauthorized(error);
            if ([403, 404, 405, 501].includes(error?.status)) return reset();
            view.message = "会话目录暂不可用，可刷新或输入会话 ID。";
        } finally {
            if (active(view, request)) {
                view.busy = false;
                render(view);
            }
        }
    }

    previous.addEventListener("click", () => {
        if (current && !current.busy && current.index > 0) void load(current, current.boundaries, current.index - 1);
    });
    next.addEventListener("click", () => {
        if (current && !current.busy && current.page?.next_after) {
            void load(current, [...current.boundaries.slice(0, current.index + 1), current.page.next_after], current.index + 1);
        }
    });
    const refreshPage = () => current && void load(current, [null], 0);
    refresh.addEventListener("click", refreshPage);
    return {
        start(connection, supported) {
            reset();
            if (!supported) return;
            current = { connection, boundaries: [null], index: 0 };
            refreshPage();
        },
        reset, refresh: refreshPage,
        forget(sessionId) {
            if (!current?.page) return;
            // 让正在读取的旧页失效，归属丢失的条目不能重新显示。
            current.request?.abort();
            current.request = undefined;
            current.busy = false;
            current.page.sessions = current.page.sessions.filter(entry => entry.session_id !== sessionId);
            render(current);
        },
        selectionChanged() { render(current); },
    };
}
