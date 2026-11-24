// 手动全量备份使用当前已授权连接，显式确认后才提交原请求。

export function bindManualBackup(ui, { getConnection, newCommand, onUnauthorized, onCompleted = () => {} }) {
    const start = ui["manual-backup"];
    const dialog = ui["backup-dialog"];
    const confirm = ui["backup-confirm"];
    const result = ui["backup-result"];
    let available = false;
    let operation;

    function clearConfirmation(current) {
        if (current?.confirmation) {
            current.connection.api.discardBackupConfirmation?.(current.confirmation);
            current.confirmation = undefined;
        }
    }

    function reset() {
        operation?.abort.abort();
        clearConfirmation(operation);
        operation = undefined;
        dialog.close();
        result.textContent = "";
        start.disabled = !available;
    }

    function active(current) {
        return available && current === operation && current.connection === getConnection()
            && !current.connection.readOnly && !current.abort.signal.aborted;
    }

    function render(current, message) {
        result.textContent = message;
        confirm.hidden = current.complete === true;
        confirm.disabled = current.busy || current.complete === true;
        confirm.textContent = current.submitted ? "重试同一备份" : current.confirmation ? "确认备份" : "请求确认";
    }

    function renew(current) {
        clearConfirmation(current);
        current.command = newCommand();
        current.submitted = false;
    }

    async function advance() {
        const current = operation;
        if (!current || !active(current) || current.busy || current.complete) return;
        if (current.confirmation && !current.submitted && performance.now() >= current.expiresAt) {
            renew(current);
            render(current, "确认已过期，请重新请求确认。");
            return;
        }
        const { api } = current.connection;
        const { signal } = current.abort;
        current.busy = true;
        render(current, current.confirmation
            ? "正在生成并验证全量备份。关闭窗口后可刷新备份状态。"
            : "正在请求确认…");
        let message;
        try {
            if (!current.confirmation) {
                const requested = performance.now();
                const confirmation = await api.prepareBackup(current.command, signal);
                if (!active(current)) {
                    api.discardBackupConfirmation?.(confirmation);
                    return;
                }
                current.confirmation = confirmation;
                current.expiresAt = requested + confirmation.expires_in_seconds * 1_000;
                message = `请在 ${confirmation.expires_in_seconds} 秒内确认生成全量备份。`;
            } else {
                current.submitted = true;
                const report = await api.confirmBackup(current.confirmation, signal);
                if (!active(current)) return;
                current.complete = true;
                clearConfirmation(current);
                const time = new Date(report.completed_at_unix_seconds * 1_000).toLocaleString("zh-CN");
                message = `备份已验证 · ${time} · ${report.file_size_bytes} 字节\n${report.backup_id}\nSHA-256 ${report.sha256}`;
                Promise.resolve().then(() => active(current) && onCompleted(current.connection)).catch(error => {
                    if (active(current) && error?.status === 401) onUnauthorized(error);
                });
            }
        } catch (error) {
            if (!active(current)) return;
            if (error?.status === 401) {
                onUnauthorized(error);
                return;
            }
            if (error?.status === 409) {
                renew(current);
                message = "确认或备份回执已失效，请重新请求确认。";
            } else if (error?.status && !error.retryable) {
                current.complete = true;
                clearConfirmation(current);
                message = "当前连接无法完成备份。";
            } else {
                // 回执可能在网络中丢失。重试同一请求和令牌，避免额外创建备份。
                message = "暂未取得备份结果，请重试同一请求。";
            }
        } finally {
            if (active(current)) {
                current.busy = false;
                if (message) render(current, message);
            }
        }
    }

    start.addEventListener("click", () => {
        const connection = getConnection();
        if (!available || !connection?.api || connection.readOnly || operation) return;
        operation = { connection, command: newCommand(), abort: new AbortController() };
        start.disabled = true;
        dialog.showModal();
        void advance();
    });
    confirm.addEventListener("click", () => void advance());
    ui["backup-close"].addEventListener("click", reset);
    dialog.addEventListener("cancel", event => {
        event.preventDefault();
        reset();
    });
    return { setAvailable(value) {
        available = value;
        if (!value && operation) reset();
        start.hidden = !value;
        start.disabled = !value || Boolean(operation);
    } };
}
