// 浏览器 WebSocket 只读。一次性票据仅用于握手子协议，连接没有消息写入口。
const PROTOCOL = "codeagent.v1";
const MAX_FRAME_LENGTH = 2 * 1024 * 1024;
const MAX_QUEUED_LENGTH = 4 * 1024 * 1024;
const OPEN_TIMEOUT = 5_000;

export function browserSocketPath(sessionId, cursor) {
    const path = `/api/v1/sessions/${encodeURIComponent(sessionId)}/events/browser-ws`;
    if (cursor == null) return path;
    return `${path}?${new URLSearchParams({ cursor })}`;
}

export function openBrowserEvents(path, ticket, signal) {
    signal.throwIfAborted();
    const page = new URL(globalThis.location.href);
    const endpoint = new URL(path, page.origin);
    if (endpoint.origin !== page.origin || endpoint.username || endpoint.password || endpoint.hash
        || !["http:", "https:"].includes(page.protocol)) {
        throw new Error("WebSocket 事件地址必须与工作台同源。");
    }
    endpoint.protocol = endpoint.protocol === "https:" ? "wss:" : "ws:";
    return new Promise((resolve, reject) => {
        let socket;
        try {
            socket = new WebSocket(endpoint, [PROTOCOL, `ticket.${ticket}`]);
        } catch {
            reject(new Error("无法启动 WebSocket 事件连接。"));
            return;
        }
        let controller;
        let opened = false;
        let finished = false;
        const stream = new ReadableStream({
            start(value) { controller = value; },
            cancel() { finish(undefined, true); },
        }, { highWaterMark: MAX_QUEUED_LENGTH, size: frame => frame.length });
        const timer = setTimeout(() => finish(new Error("WebSocket 握手超时。")), OPEN_TIMEOUT);

        function finish(error, cancelled = false) {
            if (finished) return;
            finished = true;
            clearTimeout(timer);
            signal.removeEventListener("abort", abort);
            socket.removeEventListener("open", open);
            socket.removeEventListener("message", message);
            socket.removeEventListener("error", failed);
            socket.removeEventListener("close", closed);
            if (socket.readyState < 2) socket.close();
            if (!opened) reject(error ?? new Error("WebSocket 握手未完成。"));
            else if (!cancelled) {
                if (error) controller.error(error);
                else controller.close();
            }
        }

        function open() {
            if (socket.protocol !== PROTOCOL) {
                finish(new Error("服务端选择了无效的 WebSocket 子协议。"));
                return;
            }
            clearTimeout(timer);
            opened = true;
            resolve(stream);
        }
        function message({ data }) {
            if (!opened || typeof data !== "string" || data.length === 0 || data.length > MAX_FRAME_LENGTH
                || data.length > controller.desiredSize) {
                finish(new Error("WebSocket 事件帧无效或积压超限。"));
                return;
            }
            controller.enqueue(data);
        }
        function abort() { finish(signal.reason); }
        function failed() { finish(new Error("WebSocket 事件连接失败。")); }
        function closed() { finish(); }

        socket.addEventListener("open", open);
        socket.addEventListener("message", message);
        socket.addEventListener("error", failed);
        socket.addEventListener("close", closed);
        signal.addEventListener("abort", abort, { once: true });
        if (signal.aborted) abort();
    });
}

export function socketEvent(text, sessionId) {
    const event = JSON.parse(text);
    if (!event || event.session_id !== sessionId || typeof event.event_id !== "string" || !event.event_id
        || typeof event.event_type !== "string" || !event.event_type
        || !Number.isSafeInteger(event.event_version) || event.event_version < 1
        || typeof event.occurred_at !== "string" || !event.occurred_at
        || (event.durability === "durable" ? event.stream_sequence != null
            : event.durability !== "transient" || event.cursor != null || event.sequence != null
                || !Number.isSafeInteger(event.stream_sequence) || event.stream_sequence < 1)) {
        throw new Error("服务端返回了无效的 WebSocket 事件。");
    }
    return event;
}
