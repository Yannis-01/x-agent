// 会话产物只经当前会话的授权接口读取，预览始终是纯文本。
const PAGE_SIZE = 50;
// 与 agent-server 的 side_effects::MAX_ARTIFACT_BYTES 一致。
const MAX_ARTIFACT_BYTES = 16 * 1024;
const MAX_JSON_BYTES = 16 * 1024;
export const validArtifactId = value => typeof value === "string" && value.length === 64 && /^[0-9a-f]+$/.test(value);
export const validArtifact = entry => validArtifactId(entry?.artifact_id) && validArtifactId(entry?.content_digest);

export function validateArtifactPage(page, after) {
    let position = after ?? "";
    if (!Array.isArray(page?.artifacts) || page.artifacts.length > PAGE_SIZE) {
        throw new Error("服务端返回了无效的产物列表。");
    }
    const artifacts = page.artifacts.map(entry => {
        if (!validArtifact(entry) || entry.artifact_id <= position) {
            throw new Error("服务端返回了无效的产物条目。");
        }
        position = entry.artifact_id;
        return { artifact_id: position, content_digest: entry.content_digest };
    });
    if (page.next_after !== null && (artifacts.length !== PAGE_SIZE || page.next_after !== position)) {
        throw new Error("产物分页游标无效。");
    }
    return { artifacts, next_after: page.next_after };
}

async function cancelBody(body) {
    await body?.cancel().catch(() => {});
}

async function readBounded(response, limit, signal) {
    const rawSize = response.headers.get("Content-Length");
    const declaredSize = rawSize === null ? null : Number(rawSize);
    if (rawSize !== null && (!/^\d+$/.test(rawSize) || !Number.isSafeInteger(declaredSize) || declaredSize > limit)) {
        await cancelBody(response.body);
        throw new Error("产物响应长度无效。");
    }
    if (!response.body) {
        if (declaredSize === 0) return new Uint8Array();
        throw new Error("缺少产物响应正文。");
    }
    const reader = response.body.getReader();
    const cancel = () => void reader.cancel().catch(() => {});
    signal?.addEventListener("abort", cancel, { once: true });
    const bytes = new Uint8Array(limit);
    let written = 0;
    try {
        for (;;) {
            signal?.throwIfAborted();
            const { done, value } = await reader.read();
            signal?.throwIfAborted();
            if (done) break;
            if (value.length > limit - written) throw new Error("产物响应长度超出上限。");
            bytes.set(value, written);
            written += value.length;
        }
        if (declaredSize !== null && written !== declaredSize) throw new Error("产物响应长度不一致。");
        return bytes.subarray(0, written);
    } catch (error) {
        await reader.cancel().catch(() => {});
        throw error;
    } finally {
        signal?.removeEventListener("abort", cancel);
        reader.releaseLock();
    }
}

export async function readArtifactJson(response, signal) {
    return JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(await readBounded(response, MAX_JSON_BYTES, signal)));
}

export async function readArtifact(response, entry, signal) {
    const mime = response.headers.get("Content-Type") ?? "";
    const disposition = response.headers.get("Content-Disposition");
    const filename = `${entry.artifact_id}.txt`;
    if (response.status !== 200 || !/^text\/plain(?:;\s*charset=utf-8)?$/i.test(mime)
        || ![`attachment; filename="${filename}"`, `attachment; filename=${filename}`].includes(disposition)) {
        await cancelBody(response.body);
        throw new Error("服务端返回了无效的文本产物格式。");
    }
    const bytes = await readBounded(response, MAX_ARTIFACT_BYTES, signal);
    const digest = await crypto.subtle.digest("SHA-256", bytes);
    signal?.throwIfAborted();
    const checksum = Array.from(new Uint8Array(digest), byte => byte.toString(16).padStart(2, "0")).join("");
    if (checksum !== entry.content_digest) throw new Error("产物摘要校验失败。");
    let text;
    try {
        text = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(bytes);
    } catch {
        throw new Error("产物正文含无效的 UTF-8。");
    }
    return { text, blob: new Blob([bytes], { type: "text/plain; charset=utf-8" }) };
}

export function bindSessionArtifacts(ui, { getSelection, onUnauthorized }) {
    const panel = ui["session-artifacts"];
    const list = ui["artifact-list"];
    const previous = ui["artifact-previous"];
    const next = ui["artifact-next"];
    const refresh = ui["artifact-refresh"];
    const preview = ui["artifact-preview"];
    const text = ui["artifact-preview-text"];
    const previewStatus = ui["artifact-preview-status"];
    const save = ui["artifact-save"];
    let current;
    const urls = new Set();

    function available(selection) {
        return selection?.projection.snapshot && selection.connection.sessionArtifacts === true
            && !selection.connection.readOnly && !selection.connection.loggingOut;
    }

    function active(view) {
        return view && view === current && view.selection === getSelection() && available(view.selection);
    }

    function revoke(url) {
        if (urls.delete(url)) URL.revokeObjectURL(url);
    }

    function clearPreview() {
        current?.preview?.request.abort();
        if (current) current.preview = undefined;
        for (const url of urls) revoke(url);
        preview.hidden = true;
        ui["artifact-preview-id"].textContent = "";
        ui["artifact-preview-digest"].textContent = "";
        previewStatus.textContent = "";
        text.textContent = "";
        save.hidden = true;
    }

    function render(view) {
        panel.hidden = !view;
        refresh.disabled = !view;
        previous.disabled = !view || view.busy || view.index === 0;
        next.disabled = !view || view.busy || !view.page?.next_after;
        ui["artifact-status"].textContent = view?.message ?? "";
        list.replaceChildren(...(view?.page?.artifacts ?? []).map(entry => {
            const row = list.ownerDocument.createElement("li");
            const name = list.ownerDocument.createElement("code");
            name.textContent = `${entry.artifact_id}.txt`;
            const button = list.ownerDocument.createElement("button");
            button.type = "button";
            button.className = "quiet";
            button.textContent = "预览与下载";
            button.disabled = view.busy;
            button.addEventListener("click", () => void openPreview(view, entry));
            row.append(name, button);
            return row;
        }));
    }

    async function openPreview(view, entry) {
        if (!active(view) || view.busy || !view.page.artifacts.includes(entry)) return;
        clearPreview();
        const { selection } = view;
        const request = new AbortController();
        const operation = { entry, request };
        view.preview = operation;
        preview.hidden = false;
        ui["artifact-preview-id"].textContent = `${entry.artifact_id}.txt`;
        ui["artifact-preview-digest"].textContent = entry.content_digest;
        previewStatus.textContent = "正在读取产物…";
        const pending = () => active(view) && view.preview === operation && !request.signal.aborted;
        try {
            const result = await selection.connection.api.sessionArtifact(selection.projection.sessionId, entry, request.signal);
            if (!pending()) return;
            operation.blob = result.blob;
            // 产物可能包含 HTML 或脚本，始终按文本显示。
            text.textContent = result.text;
            previewStatus.textContent = result.text ? "" : "该产物为空。";
            save.hidden = false;
        } catch (error) {
            if (!pending()) return;
            if (error?.status === 401) { clear(); return onUnauthorized(error); }
            previewStatus.textContent = "产物不可用，可能已移除。";
        }
    }

    function clear() {
        current?.request?.abort();
        clearPreview();
        current = undefined;
        render();
    }

    async function load(view, boundaries, index) {
        if (!active(view)) return;
        view.request?.abort();
        clearPreview();
        const request = new AbortController();
        view.request = request;
        view.busy = true;
        view.message = "正在读取产物列表…";
        render(view);
        const { selection } = view;
        const pending = () => active(view) && view.request === request && !request.signal.aborted;
        try {
            const page = await selection.connection.api.sessionArtifacts(selection.projection.sessionId, boundaries[index], request.signal);
            if (!pending()) return;
            Object.assign(view, { page, boundaries, index, message: page.artifacts.length ? "" : "暂无产物。" });
        } catch (error) {
            if (!pending()) return;
            if (error?.status === 401) { clear(); return onUnauthorized(error); }
            if (error?.status === 403 || error?.status === 404) view.page = undefined;
            view.message = "产物列表不可用，请刷新重试。";
        } finally {
            if (pending()) {
                view.busy = false;
                render(view);
            }
        }
    }

    refresh.addEventListener("click", () => void load(current, [undefined], 0));
    previous.addEventListener("click", () => {
        if (active(current) && !current.busy && current.index > 0) void load(current, current.boundaries, current.index - 1);
    });
    next.addEventListener("click", () => {
        if (active(current) && !current.busy && current.page?.next_after) {
            void load(current, [...current.boundaries.slice(0, current.index + 1), current.page.next_after], current.index + 1);
        }
    });
    ui["artifact-preview-close"].addEventListener("click", clearPreview);
    save.addEventListener("click", () => {
        if (!active(current) || !current.preview?.blob) return;
        const url = URL.createObjectURL(current.preview.blob);
        urls.add(url);
        const link = preview.ownerDocument.createElement("a");
        link.download = `${current.preview.entry.artifact_id}.txt`;
        link.href = url;
        preview.append(link);
        try { link.click(); } finally {
            link.remove();
            // 先让浏览器接管下载，再释放临时地址。
            setTimeout(() => revoke(url), 0);
        }
    });

    clear();
    return {
        clear,
        observe(selection) {
            if (!available(selection)) {
                if (current) clear();
                return;
            }
            if (current?.selection === selection) return;
            clear();
            current = { selection, boundaries: [undefined], index: 0 };
            return load(current, current.boundaries, 0);
        },
    };
}
