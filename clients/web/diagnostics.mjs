// 诊断包只经本机 API 读取，核验后由用户通过浏览器保存。
const TOKEN = /^[0-9a-f]{64}$/;
const MAX_ARCHIVE = 128 * 1024;
const DOWNLOAD_PREFIX = "/api/v1/diagnostics/exports/";

export function isDiagnosticToken(value) {
    return typeof value === "string" && TOKEN.test(value);
}

export function diagnosticDownloadPath(receipt) {
    return `${DOWNLOAD_PREFIX}${receipt.export_id}`;
}

export function isDiagnosticReceipt(receipt, confirmed) {
    if (receipt?.state !== (confirmed ? "ready" : "confirmation_required")
        || !Number.isSafeInteger(receipt.expires_at_unix_seconds) || receipt.expires_at_unix_seconds < 1) {
        return false;
    }
    return confirmed
        ? isDiagnosticToken(receipt.export_id) && receipt.download_path === diagnosticDownloadPath(receipt)
            && Number.isSafeInteger(receipt.size_bytes) && receipt.size_bytes >= 4 && receipt.size_bytes <= MAX_ARCHIVE
            && isDiagnosticToken(receipt.sha256)
        : isDiagnosticToken(receipt.confirmation_token);
}

export async function verifiedDiagnosticArchive(response, receipt, signal) {
    if (response.status !== 200 || response.headers.get("Content-Type") !== "application/zip" || !response.body) {
        await response.body?.cancel();
        throw new Error("服务端返回了无效的诊断包。");
    }
    const size = receipt.size_bytes;
    const declaredSize = response.headers.get("Content-Length");
    if (declaredSize !== null && declaredSize !== String(size)) {
        await response.body.cancel();
        throw new Error("诊断包长度与回执不一致。");
    }
    // 按回执分配有界缓冲区，超长时在读取途中中止，避免完整读取异常响应。
    const reader = response.body.getReader();
    const bytes = new Uint8Array(size);
    let written = 0;
    try {
        for (;;) {
            const { done, value } = await reader.read();
            if (done) break;
            if (written + value.length > size) {
                await reader.cancel();
                throw new Error("诊断包长度与回执不一致。");
            }
            bytes.set(value, written);
            written += value.length;
        }
    } finally {
        reader.releaseLock();
    }
    if (written !== size) throw new Error("诊断包长度与回执不一致。");
    if (new DataView(bytes.buffer).getUint32(0) !== 0x504b0304) throw new Error("诊断包 ZIP 格式无效。");
    const digest = await crypto.subtle.digest("SHA-256", bytes);
    signal?.throwIfAborted();
    const checksum = Array.from(new Uint8Array(digest), byte => byte.toString(16).padStart(2, "0")).join("");
    if (checksum !== receipt.sha256) throw new Error("诊断包 SHA-256 校验失败。");
    return new Blob([bytes], { type: "application/zip" });
}

export function bindDiagnosticExport(ui, getConnection, newCommand, onUnauthorized) {
    const dialog = ui["diagnostics-dialog"];
    const confirmButton = ui["diagnostics-confirm"];
    const save = ui["diagnostics-save"];
    const status = ui["diagnostics-status"];
    let current;
    let available = false;

    function reset() {
        current?.abort.abort();
        if (current?.url) URL.revokeObjectURL(current.url);
        current = undefined;
        save.removeAttribute("href");
        save.hidden = true;
        status.textContent = "";
        dialog.close();
        ui["diagnostics-export"].disabled = !available;
    }

    function isCurrent(operation) {
        return operation === current && operation.connection === getConnection();
    }

    function render(message) {
        confirmButton.hidden = Boolean(current?.url);
        confirmButton.disabled = current?.busy === true;
        confirmButton.textContent = current?.token ? "确认生成" : "请求确认";
        status.textContent = message;
    }

    async function advance() {
        const operation = current;
        if (!operation || !isCurrent(operation) || operation.busy || operation.url) return;
        const { api } = operation.connection;
        const { signal } = operation.abort;
        operation.busy = true;
        let message = "";
        render(operation.token ? "正在生成并校验诊断包…" : "正在请求确认…");
        try {
            const receipt = await api.diagnosticExport(operation.command, operation.token, signal);
            if (!isCurrent(operation)) return;
            if (!operation.token) {
                operation.token = receipt.confirmation_token;
                return;
            }
            const archive = await api.downloadDiagnosticExport(receipt, signal);
            if (!isCurrent(operation)) return;
            operation.url = URL.createObjectURL(archive);
            save.href = operation.url;
            save.hidden = false;
            message = "诊断包已校验。请选择“保存诊断包”。";
        } catch (error) {
            if (!isCurrent(operation) || signal.aborted) return;
            if (error?.status === 401) {
                onUnauthorized(error);
                return;
            }
            if (error?.status === 409 || error?.status === 404) {
                operation.command = newCommand();
                operation.token = undefined;
                message = "确认或下载已失效，请重新请求确认。";
            } else {
                // 网络异常时保留当前命令和令牌，重试可取回原先已确认的归档。
                message = "未能完成诊断包操作，请重试或关闭。";
            }
        } finally {
            if (isCurrent(operation)) {
                operation.busy = false;
                render(message);
            }
        }
    }

    ui["diagnostics-export"].addEventListener("click", () => {
        const connection = getConnection();
        if (!available || !connection?.api || connection.readOnly || current) return;
        current = { connection, abort: new AbortController(), command: newCommand() };
        ui["diagnostics-export"].disabled = true;
        dialog.showModal();
        void advance();
    });
    confirmButton.addEventListener("click", () => void advance());
    ui["diagnostics-cancel"].addEventListener("click", reset);
    dialog.addEventListener("cancel", event => {
        event.preventDefault();
        reset();
    });
    reset();
    return { reset, setAvailable(value) {
        available = value;
        if (!available && current) reset();
        ui["diagnostics-export"].hidden = !available;
        ui["diagnostics-export"].disabled = !available || Boolean(current);
    } };
}
