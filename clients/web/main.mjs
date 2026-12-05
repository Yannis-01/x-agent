// 页面仅展示服务端状态。各连接的 AbortSignal 隔离会话切换和写请求结果。

import { ApiClient, ApiError, newCommand } from "./api.mjs";
import { SessionProjection, followSession, refreshSessionRecovery, sessionRecoveryConflict,
    sessionRecoverySummary } from "./events.mjs";
import { bindPluginManagement } from "./plugins.mjs";
import { bindRuntimeApproval } from "./approvals.mjs";
import { bindNotificationInbox } from "./notifications.mjs";
import { bindMaintenanceView } from "./maintenance-view.mjs";
import { bindDiagnosticExport } from "./diagnostics.mjs";
import { bindManualBackup } from "./backup.mjs";
import { bindManualHealth } from "./health-check.mjs";
import { renderBackupOperations, renderObservations } from "./status-observation.mjs";
import { bindSessionCatalog, validSessionId } from "./session-catalog.mjs";
import { bindBranches } from "./branches.mjs";
import { bindSessionArtifacts } from "./artifacts.mjs";
import {
    canAbortPrompt, createPromptActivity, recordAbortAccepted, recordAbortNotAccepted,
    recordPromptSubmitted,
} from "./prompt-activity.mjs";
import { runCommand, retainTurnSubmission } from "./commands.mjs";

const ui = Object.fromEntries(Array.from(document.querySelectorAll("[id]"), node => [node.id, node]));
const terminal = new Set(["Cancelled", "Completed", "Failed", "Submitted"]);
const BACKUP_REFRESH_DELAY_MS = 100;
const stateLabels = {
    Active: "活动", Idle: "空闲", Archived: "已归档",
    Admitted: "排队中", Running: "运行中", WaitingApproval: "等待审批",
    Committing: "正在提交", Completed: "已完成", Failed: "失败", Cancelled: "已取消",
    Submitted: "已提交",
    Suspended: "已暂停", Recovering: "恢复中", RecoveryError: "待恢复", Reconcile: "待核对",
};
const desktopDeliveryLabels = {
    submitting: "正在提交系统通知",
    submitted: "最近通知已提交系统桌面",
    unavailable: "系统桌面不可用，请查看通知收件箱",
    interrupted: "系统通知投递中断，请查看通知收件箱",
    failed: "系统通知投递失败，请查看通知收件箱",
};
const storageFaultLabels = {
    corrupt: "主库损坏",
    disk_full: "主库磁盘空间不足",
    critical_schema_missing: "主库缺少关键 Schema 对象",
};

let connection;
let selected;
const sessionCatalog = bindSessionCatalog(ui, {
    getConnection: () => connection, getSelection: () => selected, openSession,
    onUnauthorized: error => { disconnect(); notice(error); },
});
const branches = bindBranches(ui, {
    getSelection: () => selected, canWrite: canWriteSession, renderSession: render,
    onUnauthorized: error => { disconnect(); notice(error); },
    onMissing: invalidateSelection,
    onRecoveryRequired: refreshQuarantine,
});
const sessionArtifacts = bindSessionArtifacts(ui, {
    getSelection: () => selected,
    onUnauthorized: error => {
        disconnect();
        notice(error);
    },
});
const pluginManagement = bindPluginManagement(ui, () => connection, error => {
    disconnect();
    notice(error);
});
const runtimeApproval = bindRuntimeApproval(ui, {
    getSelection: () => selected, canWrite: canWriteSession, submitCommand: command,
    onUnauthorized: error => {
        disconnect();
        notice(error);
    },
});
const notificationInbox = bindNotificationInbox(ui, {
    getConnection: () => connection, submitCommand: command, openSession,
    refreshStatus: current => refreshStatus(current, false),
    onUnauthorized: error => {
        disconnect();
        notice(error);
    },
});
const maintenanceView = bindMaintenanceView(ui, {
    getConnection: () => connection,
    onUnauthorized: error => {
        disconnect();
        notice(error);
    },
});
const diagnostics = bindDiagnosticExport(ui, () => connection, newCommand, error => {
    disconnect();
    notice(error);
});
const manualBackup = bindManualBackup(ui, {
    getConnection: () => connection, newCommand,
    onCompleted: current => refreshStatus(current, false),
    onUnauthorized: error => {
        disconnect();
        notice(error);
    },
});
const manualHealth = bindManualHealth(ui, {
    getConnection: () => connection,
    onUnauthorized: error => {
        disconnect();
        notice(error);
    },
});

function indicator(node, label, state) {
    node.textContent = label;
    node.dataset.state = state;
}

function showNotice(message) {
    ui.notice.textContent = message;
    ui.notice.hidden = !message;
}

function notice(error) {
    showNotice(error?.message ?? "");
}

async function operation(button, run) {
    if (button.disabled) return;
    button.disabled = true;
    notice();
    try {
        await run();
    } catch (error) {
        if (error?.name !== "AbortError") {
            if (error instanceof ApiError && error.status === 401) disconnect();
            notice(error);
        }
    } finally {
        button.disabled = false;
    }
}

function onSubmit(id, run) {
    ui[id].addEventListener("submit", event => {
        event.preventDefault();
        void operation(event.submitter ?? ui[id].querySelector("button"), run);
    });
}

function clearSelection() {
    branches.reset();
    sessionArtifacts.clear();
    runtimeApproval.clear();
    if (selected) cancelSessionBackup(selected);
    selected?.abort.abort();
    selected = undefined;
    sessionCatalog.selectionChanged();
    ui.session.hidden = true;
    ui["session-recovery"].hidden = true;
    ui["session-recovery-detail"].textContent = "";
    ui["empty-session"].hidden = false;
    ui.turns.replaceChildren();
    ui.events.replaceChildren();
    ui.outputs.replaceChildren();
    ui["turn-input"].value = "";
    ui["active-id"].textContent = "";
    ui["notification-target"].textContent = "";
    ui["notification-target"].hidden = true;
    ui.position.textContent = "";
    ui["session-state"].textContent = "";
    ui["session-lifecycle"].disabled = true;
    ui["session-export"].disabled = true;
    ui["export-dialog"].close();
    ui["session-delete"].disabled = true;
    ui["session-delete-confirmation"].hidden = true;
    ui["turn-controls"].disabled = true;
    ui["session-backup"].textContent = "";
    ui["session-backup"].hidden = true;
    ui["empty-session"].textContent = "打开或创建一个会话。";
    indicator(ui.subscription, "未订阅", "off");
    delete ui.subscription.dataset.transport;
}

function disconnect() {
    sessionCatalog.reset();
    diagnostics.setAvailable(false);
    manualBackup.setAvailable(false);
    manualHealth.setAvailable(false);
    notificationInbox.stop();
    pluginManagement.reset();
    clearSelection();
    connection?.abort.abort();
    connection?.api?.close();
    connection = undefined;
    maintenanceView.update();
    ui.token.value = "";
    ui.nonce.value = "";
    ui["device-id"].value = "";
    ui["session-id"].value = "";
    ui["session-title"].value = "";
    ui.summary.textContent = "";
    renderObservations(ui);
    renderBackupOperations(ui);
    ui["backup-summary"].replaceChildren();
    ui["desktop-delivery"].hidden = true;
    ui["desktop-delivery"].replaceChildren();
    ui["stop-service"].hidden = true;
    ui["stop-dialog"].close();
    ui["connect-panel"].hidden = false;
    ui.workspace.hidden = true;
    ui.disconnect.hidden = true;
    ui.logout.hidden = true;
    indicator(ui["server-state"], "未连接", "off");
}

async function refreshStatus(current, includeSessionBackup = true) {
    const request = {};
    current.statusRequest = request;
    const status = await current.api.status(current.abort.signal);
    if (connection !== current || current.statusRequest !== request) return;
    const readOnly = status.status !== "ready";
    const primaryStorageFault = readOnly && Object.hasOwn(storageFaultLabels, status.storage_fault);
    const enteringMaintenance = current.readOnly !== true && readOnly;
    const changedMode = current.readOnly !== readOnly || current.primaryStorageFault !== primaryStorageFault;
    current.readOnly = readOnly;
    current.primaryStorageFault = primaryStorageFault;
    maintenanceView.update(current);
    if (enteringMaintenance && selected?.connection === current) {
        // 模式切换后不保留待写表单和确认对话框，已经提交的命令仍由服务端裁决。
        selected.navigation = undefined;
        ui["notification-target"].textContent = "";
        ui["notification-target"].hidden = true;
        selected.deleteDraft = undefined;
        selected.exportDraft = undefined;
        ui["turn-input"].value = "";
        ui["branch-name"].value = "";
        ui["export-dialog"].close();
    }
    ui.logout.hidden = !current.browserCredential || status.can_logout !== true;
    diagnostics.setAvailable(current.diagnosticExport && !current.readOnly);
    manualBackup.setAvailable(status.can_create_backup === true && !current.readOnly);
    manualHealth.setAvailable(current.manualHealthCheck && !current.readOnly);
    pluginManagement.setReady(!current.readOnly);
    notificationInbox.refreshAvailability();
    current.canStop = status.can_stop === true;
    ui["stop-service"].hidden = !current.canStop;
    if (!current.canStop) ui["stop-dialog"].close();
    const storageDetail = current.primaryStorageFault
        ? ` · P1 主存储 · ${storageFaultLabels[status.storage_fault]} · 已进入只读维护，请检查本机存储和备份后重启服务` : "";
    ui.summary.textContent = `服务状态 ${status.status} · 活动会话 ${status.active_sessions}${storageDetail}`;
    renderObservations(ui, status.observations);
    renderBackupTime(status.last_successful_full_backup_unix_seconds);
    renderBackupOperations(ui, status);
    const desktopState = status.desktop_notification_delivery?.state;
    const desktopSummary = ui["desktop-delivery"];
    desktopSummary.hidden = !Object.hasOwn(desktopDeliveryLabels, desktopState);
    desktopSummary.textContent = desktopSummary.hidden ? "" : desktopDeliveryLabels[desktopState];
    indicator(ui["server-state"], "已连接", "on");
    if (selected?.connection === current && selected.projection.snapshot) {
        const session = selected;
        render(session);
        if (changedMode) {
            // 服务模式改变后，旧请求与旧主库位置均失效。重新验证前只展示已知备份游标。
            cancelSessionBackup(session);
            if (session.backupPosition) {
                renderSessionBackup(ui["session-backup"], session.projection.sessionId, session.backupPosition, true);
            }
        }
        if (includeSessionBackup || changedMode) {
            await refreshSessionBackup(session, changedMode && Boolean(session.backupPosition));
        }
    }
}

function renderBackupTime(seconds) {
    const summary = ui["backup-summary"];
    const date = Number.isSafeInteger(seconds) && seconds >= 0 ? new Date(seconds * 1_000) : null;
    if (!date || Number.isNaN(date.getTime())) {
        summary.textContent = "最近已验证全量备份时间未知";
        return;
    }
    const time = node("time", date.toLocaleString("zh-CN", { dateStyle: "medium", timeStyle: "short" }));
    time.dateTime = date.toISOString();
    summary.replaceChildren("最近已验证全量备份 ", time);
}

function cancelSessionBackup(current) {
    current.backupRequest?.abort.abort();
    current.backupRequest = undefined;
    clearTimeout(current.backupTimer);
    current.backupTimer = undefined;
}

async function refreshSessionBackup(current, keepPosition = false) {
    if (selected !== current || current.projection.recoveryBlocked || current.backupRequest) return;
    clearTimeout(current.backupTimer);
    current.backupTimer = undefined;
    const request = { sequence: current.projection.sequence, abort: new AbortController() };
    current.backupSequence = request.sequence;
    current.backupRequest = request;
    const panel = ui["session-backup"];
    panel.hidden = false;
    if (!keepPosition) panel.textContent = "正在读取备份状态…";
    const sessionId = current.projection.sessionId;
    const isCurrent = () => selected === current && current.backupRequest === request;
    const matchesProjection = () => current.projection.sequence === request.sequence;
    try {
        const backup = await current.connection.api.sessionBackup(sessionId, request.abort.signal);
        if (!isCurrent() || !matchesProjection()) return;
        current.backupPosition = backup;
        renderSessionBackup(panel, sessionId, backup, current.connection.readOnly);
    } catch (error) {
        if (!isCurrent()) return;
        if (error instanceof ApiError && error.status === 401) {
            disconnect();
            notice(error);
        } else if (matchesProjection()) {
            current.backupPosition = undefined;
            panel.textContent = "会话备份状态暂不可用";
        }
    } finally {
        if (isCurrent()) {
            current.backupRequest = undefined;
            if (!matchesProjection()) queueBackupRefresh(current);
        }
    }
}

function queueBackupRefresh(current) {
    if (current.backupRequest || current.backupTimer !== undefined) return;
    current.backupTimer = setTimeout(() => {
        current.backupTimer = undefined;
        void refreshSessionBackup(current);
    }, BACKUP_REFRESH_DELAY_MS);
}

function observeSessionBackup(current) {
    if (selected !== current || !current.projection.snapshot || current.projection.recoveryBlocked
        || current.backupSequence === current.projection.sequence) return;
    current.backupSequence = current.projection.sequence;
    // 新持久事件使上一轮覆盖证明失效。批量事件合并为一次查询。
    ui["session-backup"].hidden = false;
    ui["session-backup"].textContent = "正在读取备份状态…";
    queueBackupRefresh(current);
}

function renderSessionBackup(panel, sessionId, backup, readOnly) {
    const recoverable = backup.recoverable_cursor?.slice(sessionId.length + 1) ?? "未知";
    const headCursor = readOnly ? null : backup.current_cursor;
    const head = headCursor?.slice(sessionId.length + 1) ?? "未知";
    const positions = `可恢复事件序号 ${recoverable} · 主库事件序号 ${head} · `;
    const window = readOnly ? null : backup.possible_event_loss_window;
    if (!window) {
        const covered = backup.recoverable_cursor !== null && backup.recoverable_cursor === headCursor;
        panel.textContent = positions + (covered ? "已覆盖当前事件" : "可能丢失的事件时间未知");
        return;
    }
    // 只使用服务端核实的事件时间，保持毫秒精度，避免不同时间显示成同一秒。
    const earliest = backupEventTime(window.earliest_unix_millis);
    const latest = window.earliest_unix_millis === window.latest_unix_millis
        ? [] : [" 至 ", backupEventTime(window.latest_unix_millis)];
    panel.replaceChildren(positions + "可能丢失的事件时间 ", earliest, ...latest);
}

function backupEventTime(millis) {
    const date = new Date(millis);
    const time = node("time", date.toLocaleString("zh-CN", {
        year: "numeric", month: "2-digit", day: "2-digit",
        hour: "2-digit", minute: "2-digit", second: "2-digit", fractionalSecondDigits: 3,
    }));
    time.dateTime = date.toISOString();
    return time;
}

function node(tag, text, className) {
    const item = document.createElement(tag);
    if (text !== undefined) item.textContent = text;
    if (className) item.className = className;
    return item;
}

function canWriteSession(current) {
    return Boolean(current?.projection.snapshot && !current.connection.readOnly && !current.writeBlocked
        && !current.projection.recoveryBlocked);
}

function canResumeTurn(current, turnId) {
    return selected === current && canWriteSession(current) && !current.lifecyclePending && !current.deletionPending
        && !current.deleteDraft && !current.branchOperation && !current.submittingTurn && !current.resumePending
        && current.projection.canResumeTurn(turnId);
}

async function resumeTurn(current, turnId) {
    if (!canResumeTurn(current, turnId)) return;
    const version = current.projection.turns.get(turnId).state_version;
    const { api } = current.connection;
    const { signal } = current.abort;
    current.resumePending = true;
    render(current);
    try {
        const receipt = await command(current, ["resume", turnId, version],
            id => api.resumeTurn(turnId, version, id, signal));
        if (selected === current) current.projection.recordTurn(receipt);
    } catch (error) {
        sessionWriteError(current, error);
    } finally {
        current.resumePending = false;
        if (selected === current) render(current);
    }
}

function lifecycleAction(current) {
    if (!canWriteSession(current) || current.lifecyclePending || current.submittingTurn
        || current.deletionPending || current.deleteDraft || current.branchOperation || current.resumePending) return;
    const { lifecycleAction, sessionState } = current.projection;
    if (lifecycleAction && (current.lifecycleConflict ?? -1) < sessionState.state_version) return lifecycleAction;
}

function canDeleteSession(current) {
    return Boolean(canWriteSession(current) && current.projection.lifecycleAction
        && !current.submittingTurn && !current.lifecyclePending && !current.deletionPending && !current.branchOperation
        && !current.resumePending);
}

function renderDeletion(current) {
    if (current.deleteDraft?.version !== current.projection.sessionState?.state_version
        && !current.deletionPending) current.deleteDraft = undefined;
    const draft = current.deleteDraft;
    ui["session-delete"].disabled = !canDeleteSession(current) || Boolean(draft);
    ui["session-delete-confirmation"].hidden = !draft;
    ui["session-delete-confirm"].disabled = !draft || !canDeleteSession(current);
    ui["session-delete-cancel"].disabled = current.deletionPending === true;
}

function renderLifecycle(current) {
    const state = current.projection.sessionState?.state;
    ui["session-state"].textContent = stateLabels[state] ?? "会话状态未知";
    ui["session-lifecycle"].textContent = state === "Archived" ? "恢复会话" : "归档会话";
    ui["session-lifecycle"].disabled = !lifecycleAction(current);
    ui["session-export"].disabled = !canWriteSession(current)
        || !current.projection.sessionState || Boolean(current.exportPending);
    if (current.exportDraft && current.exportDraft.version !== current.projection.sessionState?.state_version) {
        current.exportDraft = undefined;
        ui["export-dialog"].close();
    }
    renderDeletion(current);
    ui["turn-controls"].disabled = !canWriteSession(current) || !current.projection.acceptsTurns
        || current.lifecyclePending || current.deletionPending || Boolean(current.deleteDraft || current.branchOperation || current.resumePending)
        || (current.connection.sessionBranches && !current.connection.promptAsync
            && !current.projection.branches.selected);
    const abortRun = ui["abort-run"];
    abortRun.hidden = !(current.connection.promptAsync && current.connection.sessionAbort);
    abortRun.disabled = !canAbortPrompt(current.promptActivity,
        canWriteSession(current) && current.projection.acceptsTurns);
}

async function exportSession(current, confirming) {
    if (!canWriteSession(current) || current.exportPending
        || confirming !== Boolean(current.exportDraft)) return;
    const version = current.projection.sessionState?.state_version;
    if (!Number.isSafeInteger(version)) return;
    const { api } = current.connection;
    const { signal } = current.abort;
    const id = current.projection.sessionId;
    const draft = current.exportDraft;
    current.exportPending = true;
    ui["session-export-confirm"].disabled = true;
    notice();
    renderLifecycle(current);
    try {
        const command = draft?.command ?? newCommand();
        const receipt = await api.sessionExport(id, version, command, draft?.token, signal);
        if (selected !== current || current.projection.recoveryBlocked) return;
        if (!confirming) {
            if (version !== current.projection.sessionState?.state_version) return;
            current.exportDraft = { version, command, token: receipt.confirmation_token };
            ui["export-dialog"].showModal();
            return;
        }
        const blob = await api.downloadSessionExport(id, receipt, signal);
        if (selected !== current || current.projection.recoveryBlocked) return;
        const url = URL.createObjectURL(blob);
        const link = node("a");
        link.href = url;
        link.download = "codeagent-session.zip";
        link.click();
        setTimeout(() => URL.revokeObjectURL(url), 30_000);
    } catch (error) {
        sessionWriteError(current, error);
    } finally {
        current.exportPending = false;
        if (selected === current) {
            if (confirming) ui["export-dialog"].close();
            ui["session-export-confirm"].disabled = false;
            renderLifecycle(current);
        }
    }
}

async function deleteSession(current, confirming) {
    if (!canDeleteSession(current) || confirming !== Boolean(current.deleteDraft)) return;
    const version = current.projection.sessionState.state_version;
    const draft = current.deleteDraft;
    if (draft && draft.version !== version) return;
    const id = draft?.command ?? newCommand();
    current.deletionPending = true;
    notice();
    renderLifecycle(current);
    try {
        const result = await current.connection.api.sessionDeletion(
            current.projection.sessionId, version, id, draft?.token, current.abort.signal,
        );
        if (selected !== current || current.projection.recoveryBlocked) return;
        if (confirming) {
            sessionCatalog.forget(current.projection.sessionId);
            clearSelection();
            ui["session-id"].value = "";
            ui["empty-session"].textContent = "会话已删除。";
        } else {
            // 保留一次令牌及原命令在当前选择中，失败重试仍使用相同命令。
            current.deleteDraft = {version, command: id, token: result.confirmation_token};
        }
    } catch (error) {
        if (error instanceof ApiError && error.status < 500 && !error.retryable) current.deleteDraft = undefined;
        sessionWriteError(current, error);
    } finally {
        current.deletionPending = false;
        if (selected === current) renderLifecycle(current);
    }
}

function sessionWriteError(current, error) {
    if (selected !== current || current.abort.signal.aborted) return;
    if (sessionRecoveryConflict(error)) return refreshQuarantine(current);
    if (error instanceof ApiError && error.status === 401) disconnect();
    if (error instanceof ApiError && [403, 404].includes(error.status)) current.writeBlocked = true;
    notice(error);
}

function invalidateSelection(current, error) {
    if (selected !== current || current.abort.signal.aborted) return;
    sessionCatalog.forget(current.projection.sessionId);
    clearSelection();
    ui["session-id"].value = "";
    ui["empty-session"].textContent = "会话已不可用，请选择其他会话。";
    notice(error);
}

function refreshQuarantine(current) {
    if (selected !== current) return;
    void refreshSessionRecovery(current.connection.api, current.projection, current.abort.signal,
        () => render(current), label => updateSubscription(current, label))
        .catch(error => sessionReadError(current, error));
}

async function changeSession(current, action) {
    const { projection } = current;
    const version = projection.sessionState.state_version;
    current.lifecyclePending = true;
    notice();
    render(current);
    try {
        const result = await command(current, ["session-lifecycle", action, version],
            id => current.connection.api.sessionLifecycle(projection.sessionId, action, version, id, current.abort.signal));
        if (selected === current) {
            projection.recordSession(result);
            sessionCatalog.refresh();
        }
    } catch (error) {
        if (selected !== current || current.abort.signal.aborted) return;
        if (sessionRecoveryConflict(error)) {
            refreshQuarantine(current);
        } else if (error instanceof ApiError && error.status === 409) {
            current.lifecycleConflict = version;
            try {
                // 读取权威状态供用户判断，保留原版本的冲突标记。
                const snapshot = await current.connection.api.snapshot(projection.sessionId, current.abort.signal);
                if (selected !== current) return;
                projection.restore(snapshot);
            } catch (refreshError) {
                sessionWriteError(current, refreshError);
                return;
            }
            sessionWriteError(current, new Error("会话状态已变化，请检查最新状态或重新打开会话。"));
        } else {
            sessionWriteError(current, error);
        }
    } finally {
        current.lifecyclePending = false;
        if (selected === current) {
            render(current);
            void loadOutputs(current);
        }
    }
}

function render(current) {
    if (selected !== current) return;
    const { projection } = current;
    ui["session-recovery"].hidden = !projection.recoveryBlocked;
    if (projection.recoveryBlocked) {
        const recovery = projection.recovery;
        updateSubscription(current, stateLabels[recovery.state]);
        const position = recovery.sequence === null ? "" : ` · 事件序号 ${recovery.sequence}`;
        const revision = recovery.revision === undefined ? "" : ` · 恢复版本 ${recovery.revision}`;
        ui["session-recovery-detail"].textContent =
            `${projection.sessionId} · ${stateLabels[recovery.state]} · ${sessionRecoverySummary(recovery)}${position}${revision}`;
        ui.session.hidden = true;
        ui["empty-session"].hidden = true;
        // 只清理当前会话的数据和未提交草稿。会话目录和全局连接保持可用。
        current.navigation = undefined;
        current.deleteDraft = undefined;
        current.exportDraft = undefined;
        cancelSessionBackup(current);
        current.backupPosition = undefined;
        current.outputs.clear();
        ui["turn-input"].value = "";
        ui.turns.replaceChildren();
        ui.events.replaceChildren();
        ui.outputs.replaceChildren();
        ui["export-dialog"].close();
        runtimeApproval.clear();
        sessionArtifacts.clear();
        branches.render(current);
        renderLifecycle(current);
        return;
    }
    ui.session.hidden = !projection.snapshot;
    ui["empty-session"].hidden = Boolean(projection.snapshot);
    ui["active-id"].textContent = projection.sessionId;
    ui.position.textContent = `事件序号 ${projection.sequence}`;
    renderRetentionDeadline(projection.snapshot?.retention_until_unix_seconds);
    const approvalRead = runtimeApproval.observe(current);
    void sessionArtifacts.observe(current);
    branches.render(current);
    renderLifecycle(current);
    const focusedTurn = document.activeElement?.dataset?.turnNavigation;
    const turnRows = new Map();
    const turns = Array.from(projection.turns.values()).reverse().map(turn => {
        const row = node("li");
        row.tabIndex = -1;
        row.dataset.turnNavigation = turn.turn_id;
        turnRows.set(turn.turn_id, row);
        const detail = node("div");
        detail.append(node("strong", turn.turn_id),
            node("p", `${stateLabels[turn.state] ?? turn.state} · 版本 ${turn.state_version}`));
        row.append(detail);
        if (projection.canResumeTurn(turn.turn_id)) {
            const resume = node("button", "恢复 Turn", "quiet");
            resume.type = "button";
            resume.disabled = !canResumeTurn(current, turn.turn_id);
            resume.addEventListener("click", () => {
                if (!resume.disabled) void resumeTurn(current, turn.turn_id);
            });
            row.append(resume);
        }
        if (!terminal.has(turn.state)) {
            const cancel = node("button", "取消", "quiet");
            cancel.type = "button";
            cancel.disabled = !canWriteSession(current) || !projection.acceptsTurns || current.lifecyclePending || current.resumePending;
            row.append(cancel);
            cancel.addEventListener("click", () => void operation(cancel, async () => {
                if (selected !== current || !canWriteSession(current) || !projection.acceptsTurns
                    || current.lifecyclePending || current.resumePending) return;
                const latest = projection.turns.get(turn.turn_id);
                if (!latest || terminal.has(latest.state)) return;
                const response = await command(current, ["cancel", latest.turn_id, latest.state_version],
                    id => current.connection.api.cancelTurn(latest.turn_id, latest.state_version,
                        "从 Web 工作台取消", id, current.abort.signal));
                if (selected === current) {
                    projection.recordTurn(response);
                    render(current);
                }
            }));
        }
        return row;
    });
    ui.turns.replaceChildren(...(turns.length ? turns : [node("li", "暂无 Turn")]));
    current.turnRows = turnRows;
    turnRows.get(focusedTurn)?.focus({ preventScroll: true });
    const navigation = current.navigation;
    if (projection.snapshot && navigation && !navigation.pending) {
        navigation.pending = true;
        void focusNotification(current, navigation, approvalRead);
    }
    const events = projection.events.slice().reverse().map(event => {
        const row = node("li");
        const detail = node("div");
        detail.append(node("strong", event.event_type));
        if (event.turn_id) detail.append(node("p", event.turn_id));
        if (event.text !== undefined) detail.append(node("p", event.text, "event-text"));
        row.append(detail, node("time", event.occurred_at));
        return row;
    });
    ui.events.replaceChildren(...(events.length ? events : [node("li", "暂无事件")]));
    renderOutputs(current);
}

async function focusNotification(current, target, approvalRead) {
    if (target.preferApproval) await approvalRead;
    if (selected !== current || current.navigation !== target || current.abort.signal.aborted) return;
    current.navigation = undefined;
    // 只在本次快照与审批读取的绑定匹配时定位，审批已变化则回到 Turn。
    if (target.preferApproval && runtimeApproval.focus(current, target.turnId)) return;
    const row = current.turnRows.get(target.turnId);
    if (row) {
        row.focus();
    } else if (target.turnId) {
        const message = ui["notification-target"];
        message.textContent = `通知关联 Turn ${target.turnId} · 当前会话视图未包含该 Turn。`;
        message.hidden = false;
        message.focus();
    } else {
        ui["active-title"].focus();
    }
}

function renderRetentionDeadline(seconds) {
    const item = ui["session-retention"];
    const deadline = Number.isSafeInteger(seconds) ? new Date(seconds * 1_000) : null;
    item.hidden = !deadline || Number.isNaN(deadline.getTime());
    item.replaceChildren();
    if (item.hidden) return;
    const timestamp = node("time", deadline.toLocaleString("zh-CN", { dateStyle: "medium", timeStyle: "short" }));
    timestamp.dateTime = deadline.toISOString();
    item.append("会话保留截止 ", timestamp);
}

function renderOutputs(current) {
    if (selected !== current) return;
    const rows = Array.from(current.projection.outputs).reverse().map(([id, turnId]) => {
        const row = node("li");
        const output = current.outputs.get(id);
        const detail = node("div");
        detail.append(node("strong", turnId));
        if (output?.turn_id === turnId) {
            // 模型输出视为纯文本，禁止解析其中的标记。
            detail.append(node("p", output.text, "output-text"));
        } else if (output === null) {
            const retry = node("button", "重新读取正文", "quiet");
            retry.type = "button";
            retry.addEventListener("click", () => {
                current.outputs.delete(id);
                renderOutputs(current);
                void loadOutputs(current);
            });
            detail.append(node("p", "正文暂不可用"), retry);
        } else {
            detail.append(node("p", "正在读取正文…"));
        }
        row.append(detail);
        return row;
    });
    const live = Array.from(current.projection.liveDrafts).reverse().map(([turnId, draft]) => {
        const row = node("li");
        const detail = node("div");
        detail.append(node("strong", `${turnId} · ${draft.incomplete ? "部分实时预览" : "实时预览"}`));
        if (draft.text) detail.append(node("p", draft.text, "output-text"));
        if (draft.progress) detail.append(node("p", draft.progress));
        row.append(detail);
        return row;
    });
    const outputRows = [...live, ...rows];
    ui.outputs.replaceChildren(...(outputRows.length ? outputRows : [node("li", "暂无助手回复")]));
}

async function loadOutputs(current) {
    if (selected !== current || current.projection.recoveryBlocked) return;
    if (current.loadingOutputs) {
        current.reloadOutputs = true;
        return;
    }
    current.loadingOutputs = true;
    try {
        const { projection, outputs } = current;
        for (const id of outputs.keys()) {
            if (!projection.outputs.has(id)) outputs.delete(id);
        }
        // 限于一次读取请求，切换会话时可停止等待正文。
        for (const [id, turnId] of projection.outputs) {
            if (selected !== current || current.abort.signal.aborted) return;
            if (outputs.get(id) === null || outputs.get(id)?.turn_id === turnId) continue;
            try {
                const output = await current.connection.api.getMessage(projection.sessionId, id, current.abort.signal);
                if (projection.outputs.get(id) === turnId) {
                    outputs.set(id, output.turn_id === turnId ? output : null);
                }
            } catch (error) {
                if (selected !== current || current.abort.signal.aborted) return;
                if (error instanceof ApiError && error.status === 401) {
                    disconnect();
                    notice(error);
                    return;
                }
                if (projection.outputs.get(id) === turnId) outputs.set(id, null);
            }
            renderOutputs(current);
        }
    } finally {
        current.loadingOutputs = false;
        if (current.reloadOutputs) {
            current.reloadOutputs = false;
            void loadOutputs(current);
        }
    }
}

function openSession(sessionId, target) {
    if (!connection || !validSessionId(sessionId)) return;
    clearSelection();
    const current = {
        projection: new SessionProjection(sessionId),
        abort: new AbortController(),
        connection,
        commands: new Map(),
        outputs: new Map(),
        navigation: target,
        promptActivity: createPromptActivity(),
    };
    selected = current;
    sessionCatalog.selectionChanged();
    ui["session-id"].value = sessionId;
    ui["empty-session"].textContent = "正在读取会话快照…";
    void followSession(connection.api, current.projection, {
        signal: current.abort.signal,
        streaming: current.connection.streaming,
        websocket: current.connection.websocketEvents,
        update: () => {
            render(current);
            observeSessionBackup(current);
            void loadOutputs(current);
        },
        updatePreview: () => {
            if (current.previewFrame) return;
            // 同一屏幕刷新周期的多个 Token 共用一次预览绘制。
            current.previewFrame = requestAnimationFrame(() => {
                current.previewFrame = undefined;
                renderOutputs(current);
            });
        },
        state: (label, transport) => updateSubscription(current, label, transport),
    }).catch(error => sessionReadError(current, error));
}

function updateSubscription(current, label, transport) {
    if (selected !== current) return;
    if (transport) ui.subscription.dataset.transport = transport;
    else delete ui.subscription.dataset.transport;
    indicator(ui.subscription, label, ["已订阅", "正在轮询"].includes(label) ? "on" : "waiting");
}

function sessionReadError(current, error) {
    if (selected !== current) return;
    if (error instanceof ApiError && error.status === 401) disconnect();
    else {
        if (error instanceof ApiError && [403, 404].includes(error.status)) return invalidateSelection(current, error);
        indicator(ui.subscription, "订阅已停止", "off");
        ui["empty-session"].textContent = "打开或创建一个会话。";
    }
    notice(error);
}

async function command(owner, values, execute, retain) {
    try {
        return await runCommand(owner.commands, values, identity => {
            if (owner.projection?.recoveryBlocked) {
                throw new ApiError(409, { code: "session_recovery_required", retryable: false });
            }
            return execute(identity);
        }, retain);
    } catch (error) {
        if (owner.projection && sessionRecoveryConflict(error)) {
            refreshQuarantine(owner);
            throw new ApiError(409, { code: "session_recovery_required", detail: "会话需要恢复复验。", retryable: false });
        }
        throw error;
    }
}

async function startConnection(createClient, browserCredential = false) {
    if (connection) return;
    const current = { abort: new AbortController(), commands: new Map(), browserCredential };
    connection = current;
    try {
        current.api = await createClient(current.abort.signal);
        if (connection !== current) {
            current.api.close();
            return;
        }
        const capabilities = await current.api.capabilities(current.abort.signal);
        if (capabilities.protocol_version !== "codeagent.v1" || !capabilities.transports?.includes("http")) {
            throw new Error("服务端协议版本或 HTTP 能力不受支持。");
        }
        current.streaming = capabilities.transports.includes("sse");
        current.promptAsync = capabilities.features?.includes("prompt_async") === true;
        current.sessionAbort = capabilities.features?.includes("session_abort") === true;
        current.websocketEvents = browserCredential && typeof WebSocket === "function"
            && capabilities.features?.includes("browser_websocket_events") === true;
        current.sessionBranches = capabilities.features?.includes("session_branches") === true;
        current.sessionArtifacts = capabilities.features?.includes("session_artifacts") === true;
        current.diagnosticExport = capabilities.features?.includes("diagnostics_export") === true;
        current.manualHealthCheck = capabilities.features?.includes("manual_health_check") === true;
        await refreshStatus(current);
        if (connection !== current) return;
        ui["connect-panel"].hidden = true;
        ui.workspace.hidden = false;
        sessionCatalog.start(current, capabilities.features?.includes("session_catalog") === true);
        ui.disconnect.hidden = false;
        ui["session-id"].focus();
        if (capabilities.features?.includes("notification_inbox")) void notificationInbox.start(current);
    } catch (error) {
        if (connection === current) disconnect();
        throw error;
    }
}

onSubmit("bootstrap", () => {
    const device = ui["device-id"].value.trim();
    const nonce = ui.nonce.value.trim();
    ui.nonce.value = "";
    return startConnection(signal => ApiClient.redeem(device, nonce, signal), true);
});

onSubmit("connect", () => {
    const token = ui.token.value;
    ui.token.value = "";
    return startConnection(() => new ApiClient(token));
});

onSubmit("open-session", () => {
    const sessionId = ui["session-id"].value.trim();
    if (connection && sessionId) openSession(sessionId);
});

onSubmit("create-session", async () => {
    const current = connection;
    const title = ui["session-title"].value.trim();
    if (current?.readOnly !== false || !title) return;
    const created = await command(current, ["create", title],
        id => connection === current && !current.readOnly
            ? current.api.createSession(title, id, current.abort.signal) : undefined);
    if (created && connection === current && !current.readOnly) {
        ui["session-title"].value = "";
        sessionCatalog.refresh();
        openSession(created.session_id);
    }
});

onSubmit("submit-turn", async () => {
    const current = selected;
    const input = ui["turn-input"].value;
    if (!canWriteSession(current) || current.lifecyclePending || current.submittingTurn
        || current.deletionPending || current.deleteDraft || current.branchOperation || current.resumePending
        || !current.projection.acceptsTurns || !input.trim()) return;
    const promptMode = current.connection.promptAsync === true;
    const branch = current.connection.sessionBranches ? current.projection.branches.selected : undefined;
    if (!promptMode && current.connection.sessionBranches && !branch) return;
    current.submittingTurn = true;
    renderLifecycle(current);
    try {
        if (promptMode) {
            const receipt = await current.connection.api.submitPrompt(
                current.projection.sessionId, input, current.abort.signal);
            if (selected === current) {
                recordPromptSubmitted(current.promptActivity);
                // v2 prompt returns a runtime receipt, not a persisted Turn.
                current.projection.recordTurn({
                    turn_id: receipt.prompt_id || receipt.commandUuid,
                    state: "Submitted",
                    state_version: 0,
                });
                ui["turn-input"].value = "";
            }
        } else {
            const turn = await command(current, ["submit", branch?.branch_id ?? null, input],
                id => current.connection.api.submitTurn(current.projection.sessionId, input, id,
                    current.abort.signal, branch),
                retainTurnSubmission);
            if (selected === current) {
                current.projection.recordTurn(turn);
                ui["turn-input"].value = "";
            }
        }
    } catch (error) {
        sessionWriteError(current, error);
    } finally {
        current.submittingTurn = false;
        render(current);
    }
});

ui["abort-run"].addEventListener("click", () => {
    const current = selected;
    if (!current || !canAbortPrompt(current.promptActivity,
        canWriteSession(current) && current.projection.acceptsTurns)) return;
    const { api } = current.connection;
    const { signal } = current.abort;
    current.promptActivity.abortPending = true;
    renderLifecycle(current);
    void (async () => {
        try {
            const accepted = await api.abortSession(current.projection.sessionId, signal);
            if (selected !== current) return;
            if (accepted) {
                recordAbortAccepted(current.promptActivity);
                showNotice("已请求停止当前运行；排队中的提交会在其后继续。");
            } else {
                recordAbortNotAccepted(current.promptActivity);
                showNotice("当前没有正在运行的对话。");
            }
        } catch (error) {
            if (selected === current) sessionWriteError(current, error);
        } finally {
            current.promptActivity.abortPending = false;
            if (selected === current) render(current);
        }
    })();
});

ui["session-lifecycle"].addEventListener("click", () => {
    const action = lifecycleAction(selected);
    if (action) void changeSession(selected, action);
});
ui["session-delete"].addEventListener("click", () => void deleteSession(selected, false));
ui["session-export"].addEventListener("click", () => void exportSession(selected, false));
ui["session-export-confirm"].addEventListener("click", () => void exportSession(selected, true));
ui["export-dialog"].addEventListener("close", () => {
    if (selected) selected.exportDraft = undefined;
});
ui["session-delete-confirm"].addEventListener("click", () => void deleteSession(selected, true));
ui["session-delete-cancel"].addEventListener("click", () => {
    if (!selected || selected.deletionPending) return;
    selected.deleteDraft = undefined;
    renderLifecycle(selected);
});
ui["refresh-status"].addEventListener("click", () => {
    if (connection) void operation(ui["refresh-status"], () => refreshStatus(connection));
});
ui["stop-service"].addEventListener("click", () => {
    if (connection?.canStop) ui["stop-dialog"].showModal();
});
ui["stop-cancel"].addEventListener("click", () => ui["stop-dialog"].close());
ui["stop-confirm"].addEventListener("click", () => {
    const current = connection;
    ui["stop-dialog"].close();
    if (!current?.canStop) return;
    void operation(ui["stop-service"], async () => {
        await current.api.stopService(current.abort.signal);
        if (connection !== current) return;
        disconnect();
        indicator(ui["server-state"], "已请求停止", "waiting");
    });
});
ui.disconnect.addEventListener("click", () => {
    notice();
    disconnect();
    ui["device-id"].focus();
});
ui.logout.addEventListener("click", () => {
    const current = connection;
    if (!current || ui.logout.hidden) return;
    void operation(ui.logout, async () => {
        current.loggingOut = true;
        sessionArtifacts.clear();
        try {
            await current.api.logout(current.abort.signal);
        } catch (error) {
            if (connection !== current) return;
            // 撤销回执丢失后重试可能收到 401，此时该凭据已无法继续使用。
            if (!(error instanceof ApiError && error.status === 401)) {
                current.loggingOut = false;
                if (selected?.connection === current) void sessionArtifacts.observe(selected);
                throw error;
            }
        }
        if (connection !== current) return;
        disconnect();
        indicator(ui["server-state"], "凭据已注销", "off");
        ui["device-id"].focus();
    });
});
window.addEventListener("pagehide", disconnect);
