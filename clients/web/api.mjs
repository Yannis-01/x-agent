// 公开协议适配；令牌只保留在当前页面内存。
import { diagnosticDownloadPath, isDiagnosticReceipt, isDiagnosticToken, verifiedDiagnosticArchive } from "./diagnostics.mjs";
import { validObservations, validWorkerDependencies, validWorkerFault } from "./status-observation.mjs";
import { validSessionId, validateSessionPage } from "./session-catalog.mjs";
import { isForkEventId, validBranchId } from "./branches.mjs";
import { browserSocketPath, openBrowserEvents } from "./websocket-events.mjs";
import { validatePluginInventory } from "./plugin-inventory.mjs";
import { validManualHealth } from "./health-check.mjs";
import { readArtifact, readArtifactJson, validArtifact, validArtifactId, validateArtifactPage } from "./artifacts.mjs";

export class ApiError extends Error {
    #cursorRecovery;

    constructor(status, problem = {}) {
        const detail = typeof problem.detail === "string" ? problem.detail : undefined;
        super(detail ?? `HTTP ${status}`);
        this.name = "ApiError";
        // 用外层 HTTP 状态判定请求结果，兼容未给出状态或正文状态不一致的服务。
        this.status = status;
        this.type = typeof problem.type === "string" ? problem.type : undefined;
        this.title = typeof problem.title === "string" ? problem.title : undefined;
        this.code = typeof problem.code === "string" ? problem.code : undefined;
        this.detail = detail;
        this.instance = typeof problem.instance === "string" ? problem.instance : undefined;
        this.request_id = typeof problem.request_id === "string" ? problem.request_id : undefined;
        this.retry_after = Number.isSafeInteger(problem.retry_after) && problem.retry_after >= 0
            ? problem.retry_after : undefined;
        this.details = problem.details && typeof problem.details === "object" && !Array.isArray(problem.details)
            ? problem.details : undefined;
        this.retryable = problem.retryable === true;
        this.explicitlyNonRetryable = problem.retryable === false;
        if (this.explicitlyNonRetryable && ((status === 409 && this.code === "conflict")
            || (status === 400 && this.code === "validation"))) {
            this.#cursorRecovery = { cursor: problem.cursor, snapshot: problem.snapshot };
        }
    }

    cursorRecoverySnapshot(sessionId) {
        const { cursor, snapshot } = this.#cursorRecovery ?? {};
        if (validCursorRecoverySnapshot(snapshot, sessionId)
            && cursor === `${sessionId}:${snapshot.last_sequence}`) {
            return snapshot;
        }
    }
}

function validCursorRecoverySnapshot(snapshot, sessionId) {
    if (snapshot?.session_id !== sessionId
        || !validRevision(snapshot.last_sequence) || !validRevision(snapshot.state_version)
        || typeof snapshot.state !== "string" || !snapshot.state
        || ["RecoveryError", "Recovering"].includes(snapshot.state)
        || (snapshot.recovery != null && snapshot.recovery.state !== "Active")) {
        return false;
    }
    const nullableFields = ["snapshot_id", "snapshot_json", "schema_version"];
    if (!nullableFields.every(key => Object.hasOwn(snapshot, key)
        && (snapshot[key] === null || typeof snapshot[key] === "string"))) return false;
    if (snapshot.snapshot_json === null) {
        return snapshot.last_sequence === 0 && snapshot.snapshot_id === null && snapshot.schema_version === null;
    }
    if (!snapshot.snapshot_id || !snapshot.schema_version) return false;
    try {
        const content = JSON.parse(snapshot.snapshot_json);
        const record = value => value != null && typeof value === "object" && !Array.isArray(value);
        if (!record(content) || (Object.hasOwn(content, "session") && content.session?.session_id !== sessionId)
            || (Object.hasOwn(content, "last_sequence") && content.last_sequence !== snapshot.last_sequence)) {
            return false;
        }
        const label = value => typeof value === "string" && Boolean(value.trim());
        const validList = (key, validate) => !Object.hasOwn(content, key)
            || (Array.isArray(content[key]) && content[key].every(item => record(item) && validate(item)));
        return validList("active_turns", turn => label(turn.turn_id) && label(turn.state)
            && validRevision(turn.state_version) && (turn.checkpoint_id == null || label(turn.checkpoint_id)))
            && validList("messages", message => label(message.role)
                && (message.role !== "assistant" || (label(message.message_id) && label(message.turn_id))));
    } catch {
        return false;
    }
}

export function newCommand() {
    return { request_id: crypto.randomUUID(), idempotency_key: crypto.randomUUID() };
}

const segment = encodeURIComponent;
const validSegment = value => typeof value === "string" && value.trim() && value !== "." && value !== "..";
const API_BASE_PATHS = { 1: "/api/v1", 2: "/api/v2" };
const localRequest = { mode: "same-origin", credentials: "omit", redirect: "error", cache: "no-store" };
const browserSecret = value => typeof value === "string" && /^[0-9a-f]{64}$/i.test(value);
const validExportSize = size => Number.isSafeInteger(size) && size > 0 && size <= 20 * 1024 * 1024;
const validDigest = value => typeof value === "string" && /^[0-9a-f]{64}$/.test(value);
const validRevision = value => Number.isSafeInteger(value) && value >= 0;

function validatePromptReceipt(receipt, sessionId) {
    if (receipt?.session_id !== sessionId
        || !["started", "queued"].includes(receipt.status)
        || typeof receipt.prompt_id !== "string"
        || typeof receipt.message_id !== "string"
        || typeof receipt.workspace_id !== "string"
        || (receipt.status === "started" && !receipt.prompt_id)
        || (receipt.status === "queued"
            && (typeof receipt.commandUuid !== "string" || !receipt.commandUuid))) {
        throw new Error("服务端返回了无效的 prompt 回执。");
    }
    return receipt;
}
const workerResourceFields = new Set(["cpu_millis", "resident_memory_bytes", "disk_used_bytes", "active_calls"]);

function validWorkerResources(value) {
    if (!value || typeof value !== "object" || Array.isArray(value)) return false;
    const fields = Object.entries(value);
    return fields.length > 0 && fields.every(([key, reading]) => workerResourceFields.has(key) && validRevision(reading));
}

function validWorkerHealth(runtime) {
    const health = runtime.worker_health;
    if (health === undefined) return true;
    if (!health || typeof health.managed !== "boolean"
        || !["ready", "unavailable", "not_selected"].includes(health.connection)) return false;
    const selected = runtime.active_version !== null;
    if ((health.connection !== "not_selected") !== selected
        || (!health.managed && (!selected || runtime.previous_version !== null || runtime.revision !== 0))) return false;
    if (health.resources !== undefined && (health.connection !== "ready" || !validWorkerResources(health.resources))) return false;
    if (health.last_fault !== undefined && (!selected || !validWorkerFault(health.last_fault))) return false;
    if (health.dependencies !== undefined && (health.connection !== "ready" || !validWorkerDependencies(health.dependencies))) return false;
    const window = health.window;
    if (window === undefined) return true;
    if (!window || health.connection !== "ready") return false;
    const states = { closed: ["healthy"], open: ["unhealthy"], half_open: ["unhealthy", "degraded"] };
    return typeof window.breaker === "string" && Object.hasOwn(states, window.breaker) && states[window.breaker].includes(window.state)
        && validRevision(window.window_seconds) && window.window_seconds > 0
        && validRevision(window.samples) && validRevision(window.p95_latency_ms)
        && validRevision(window.error_rate_basis_points) && window.error_rate_basis_points <= 10000
        && (window.baseline_latency_ms === null || validRevision(window.baseline_latency_ms));
}

function validWasiHealth(runtime) {
    const health = runtime.wasi_health;
    if (health === undefined) return true;
    if (!health || runtime.worker_health !== undefined || typeof health.managed !== "boolean"
        || !["ready", "unhealthy", "not_selected", "unavailable"].includes(health.state)) return false;
    const selected = runtime.active_version !== null;
    if ((health.state !== "not_selected") !== selected
        || (!health.managed && (!selected || runtime.previous_version !== null || runtime.revision !== 0))) return false;
    return health.state === "unhealthy"
        ? ["fuel", "memory", "table", "message_bytes", "deadline"].includes(health.exhausted_resource)
        : health.exhausted_resource === null;
}
const validPluginPin = (version, digest) => version === null ? digest === null : validSegment(version) && validDigest(digest);
const hasPluginPins = result => validPluginPin(result?.active_version, result?.active_package_sha256)
    && validPluginPin(result?.previous_version, result?.previous_package_sha256);
const runtimeApprovalId = value => typeof value === "string" && /^approval-turn-[0-9a-f]{32}$/.test(value);
const shortLabel = value => typeof value === "string" && value.length <= 256 && Boolean(value.trim());
const validTimestamp = value => typeof value === "string" && Number.isFinite(Date.parse(value));
const noticeKey = value => typeof value === "string" && value.length <= 512 && Boolean(value.trim())
    && !/[\u0000-\u001f\u007f-\u009f]/.test(value);
const notificationReference = value => value === null || noticeKey(value);

function validNotification(item) {
    return item != null && validSegment(item.notification_id) && noticeKey(item.notification_id) && noticeKey(item.event_id)
        && notificationReference(item.session_id) && notificationReference(item.turn_id)
        && (item.session_id !== null || item.turn_id === null) && item.state === "pending"
        && [item.category, item.severity, item.title, item.suggested_action].every(shortLabel)
        && validRevision(item.resource_version) && validTimestamp(item.occurred_at);
}

function isSessionCursor(cursor, sessionId) {
    if (cursor === null) return true;
    const prefix = `${sessionId}:`;
    if (typeof cursor !== "string" || !cursor.startsWith(prefix)) return false;
    // 事件序号为 i64，保留字符串精度并校验服务端返回的规范格式。
    const sequence = cursor.slice(prefix.length);
    return /^(?:0|[1-9][0-9]{0,18})$/.test(sequence) && BigInt(sequence) <= 9_223_372_036_854_775_807n;
}

function hasValidBackupWindow(backup, sessionId) {
    const window = backup.possible_event_loss_window;
    // 兼容早期服务。缺失和 null 都表示没有已证实的时间范围。
    if (window == null) return true;
    if (typeof window !== "object" || Array.isArray(window) || Object.keys(window).length !== 2) return false;
    const earliest = window.earliest_unix_millis;
    const latest = window.latest_unix_millis;
    if (!Number.isSafeInteger(earliest) || !Number.isSafeInteger(latest)
        || earliest < 0 || latest < earliest || latest > 8_640_000_000_000_000
        || !Number.isSafeInteger(backup.last_successful_full_backup_unix_seconds)
        || backup.last_successful_full_backup_unix_seconds < 0
        || backup.recoverable_cursor === null || backup.current_cursor === null) return false;
    const offset = sessionId.length + 1;
    return BigInt(backup.current_cursor.slice(offset)) > BigInt(backup.recoverable_cursor.slice(offset));
}

export class ApiClient {
    #token;
    #csrfToken;
    #fetch;
    #socketLifetime = new AbortController();
    #backupConfirmations = new WeakMap();

    constructor(token, fetchImpl = globalThis.fetch.bind(globalThis)) {
        if (!token || /[^!-~]/.test(token)) throw new Error("请输入有效的本机令牌。");
        this.#token = token;
        this.#fetch = fetchImpl;
    }

    static async redeem(deviceId, nonce, signal, fetchImpl = globalThis.fetch.bind(globalThis)) {
        if (!deviceId || !browserSecret(nonce)) throw new Error("请输入有效的设备 ID 和一次性连接码。");
        // 浏览器自动为同源 POST 加上 Origin。引导凭据只通过 JSON 正文交给兑换端点。
        const response = await fetchImpl("/api/v1/auth/browser/redeem", {
            ...localRequest,
            method: "POST",
            headers: new Headers({ "Content-Type": "application/json", Accept: "application/json" }),
            body: JSON.stringify({ device_id: deviceId, nonce }),
            signal,
        });
        if (!response.ok) {
            throw new ApiError(response.status, {
                detail: response.status === 401
                    ? "连接码无效或已使用。请从启动器获取新的连接码。"
                    : "无法兑换连接码。",
            });
        }
        const credentials = await response.json().catch(() => null);
        if (!browserSecret(credentials?.token) || !browserSecret(credentials?.csrf_token)
            || !Number.isSafeInteger(credentials.expires_at) || credentials.expires_at <= 0) {
            throw new Error("服务端返回了无效的浏览器凭据。");
        }
        const client = new ApiClient(credentials.token, fetchImpl);
        client.#csrfToken = credentials.csrf_token;
        return client;
    }

    close() {
        this.#socketLifetime.abort();
        this.#token = "";
        this.#csrfToken = undefined;
        this.#backupConfirmations = new WeakMap();
    }

async #request(path, { body, signal, cursor, limit, after, sessionId, lastEventId, streaming = false, accept, boundedError = false, apiVersion = 1 } = {}) {
        if (!this.#token) throw new Error("客户端已断开。");
        const apiBasePath = API_BASE_PATHS[apiVersion];
        if (!apiBasePath) throw new Error("无效的 API 版本。");
        const headers = new Headers({
            Authorization: `Bearer ${this.#token}`,
            Accept: accept ?? (streaming ? "text/event-stream" : "application/json"),
        });
        if (body) {
            headers.set("Content-Type", "application/json");
            if (this.#csrfToken) headers.set("X-CodeAgent-CSRF", this.#csrfToken);
        }
        // 游标位置不是凭据。参数和请求送往固定的同源公开 API。
        const query = new URLSearchParams();
        if (limit) query.set("limit", limit);
        if (after) query.set("after", after);
        if (sessionId) query.set("session_id", sessionId);
        if (lastEventId) headers.set("Last-Event-ID", lastEventId);
        if (cursor) query.set("cursor", cursor);
        const search = query.toString();
        const url = `${apiBasePath}${path}${search ? `?${search}` : ""}`;
        const response = await this.#fetch(url, {
            ...localRequest,
            method: body ? "POST" : "GET",
            headers,
            signal,
            body: body ? JSON.stringify(body) : undefined,
        });
        if (!response.ok) {
            const parsed = await (boundedError ? readArtifactJson(response, signal) : response.json()).catch(() => null);
            throw new ApiError(response.status, parsed ?? {});
        }
        return response;
    }

    async manualHealth(signal) {
        const report = await (await this.#request("/status/health-check", { body: {}, signal })).json();
        if (!validManualHealth(report)) throw new Error("服务端返回了无效的健康报告。");
        return report;
    }

    async status(signal) {
        const response = await (await this.#request("/status", { signal })).json();
        if (!validObservations(response?.observations)) throw new Error("服务端返回了无效的运行观测。");
        return response;
    }

    async recovery(signal) {
        const report = await (await this.#request("/recovery", { signal })).json();
        const { state, sessions_checked, issues, recoverable_turns } = report ?? {};
        if (!["Ready", "RecoveryError"].includes(state)
            || ![sessions_checked, issues, recoverable_turns].every(validRevision)) {
            throw new Error("服务端返回了无效的恢复报告。");
        }
        return { state, sessions_checked, issues, recoverable_turns };
    }

    async logout(signal) {
        const response = await this.#request("/auth/logout", { body: {}, signal });
        if (response.status !== 204) throw new Error("服务端返回了无效的注销回执。");
    }

    async notificationList(after, signal) {
        if (after != null && !noticeKey(after)) throw new Error("无效的通知分页位置。");
        const page = await (await this.#request("/notifications", { limit: 50, after, signal })).json();
        if (!Array.isArray(page?.notifications) || page.notifications.length > 50
            || page.notifications.some((item, index) => !validNotification(item)
                || item.notification_id <= (index ? page.notifications[index - 1].notification_id : after ?? ""))
            || (page.next_after !== null && (page.notifications.length !== 50
                || page.next_after !== page.notifications.at(-1).notification_id))) {
            throw new Error("服务端返回了无效的通知列表。");
        }
        return page;
    }

    async acknowledgeNotification(item, command, signal) {
        if (!validNotification(item) || !shortLabel(command?.request_id) || !shortLabel(command?.idempotency_key)) {
            throw new Error("无效的通知确认绑定。");
        }
        const response = await this.#request(`/notifications/${segment(item.notification_id)}/acknowledge`, {
            body: { event_id: item.event_id, resource_version: item.resource_version,
                request_id: command.request_id, idempotency_key: command.idempotency_key }, signal,
        });
        const receipt = await response.json();
        if (receipt?.notification_id !== item.notification_id || receipt.event_id !== item.event_id
            || receipt.resource_version !== item.resource_version || receipt.state !== "acknowledged"
            || !validTimestamp(receipt.acknowledged_at)) {
            throw new Error("服务端返回了无效的通知确认回执。");
        }
        return receipt;
    }

    async stopService(signal) {
        const response = await this.#request("/status/stop", { body: { confirm: true }, signal });
        if (response.status !== 202) throw new Error("服务端返回了无效的停机回执。");
    }

    async prepareBackup(command, signal) {
        const request_id = command?.request_id;
        const idempotency_key = command?.idempotency_key;
        if (![request_id, idempotency_key].every(value => shortLabel(value)
            && !/[\u0000-\u001f\u007f-\u009f]/.test(value) && new TextEncoder().encode(value).length <= 128)) {
            throw new Error("备份请求标识无效。");
        }
        const body = { request_id, idempotency_key };
        const response = await this.#request("/backups", { body, signal });
        const reply = await response.json();
        signal?.throwIfAborted();
        if (!this.#token) throw new Error("客户端已断开。");
        const expiry = reply?.expires_in_seconds;
        if (response.status !== 202 || reply?.state !== "confirmation_required" || !validDigest(reply.confirmation_token)
            || !Number.isInteger(expiry) || expiry < 1 || expiry > 60) {
            throw new Error("服务端返回了无效的备份确认。");
        }
        // 原请求与确认凭据绑定到当前客户端，句柄仅暴露剩余时间。
        const confirmation = Object.freeze({ expires_in_seconds: expiry });
        this.#backupConfirmations.set(confirmation, { ...body, confirmation_token: reply.confirmation_token });
        return confirmation;
    }

    async confirmBackup(confirmation, signal) {
        const body = this.#backupConfirmations.get(confirmation);
        if (!body) throw new Error("备份确认不属于当前连接。");
        const timeout = AbortSignal.timeout(300_000);
        const active = signal ? AbortSignal.any([signal, timeout]) : timeout;
        const response = await this.#request("/backups", { body, signal: active });
        const reply = await response.json();
        const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(body.idempotency_key)));
        const expected = `manual-${Array.from(digest, byte => byte.toString(16).padStart(2, "0")).join("")}`;
        active.throwIfAborted();
        const time = reply?.completed_at_unix_seconds;
        if (response.status !== 202 || reply?.state !== "completed" || reply.backup_id !== expected
            || !validDigest(reply.sha256) || !Number.isSafeInteger(reply.file_size_bytes) || reply.file_size_bytes < 1
            || !Number.isSafeInteger(time) || time < 0 || time > 8_640_000_000_000) {
            throw new Error("服务端返回了无效的备份回执。");
        }
        return { state: "completed", backup_id: expected, completed_at_unix_seconds: time,
            file_size_bytes: reply.file_size_bytes, sha256: reply.sha256 };
    }

    discardBackupConfirmation(confirmation) {
        this.#backupConfirmations.delete(confirmation);
    }

    async capabilities(signal) {
        return (await this.#request("/capabilities", { signal })).json();
    }

    async sessionCatalog(after, limit = 25, signal) {
        if ((after != null && !validSessionId(after)) || !Number.isInteger(limit) || limit < 1 || limit > 100) {
            throw new Error("会话目录的分页边界无效。");
        }
        const page = await (await this.#request("/sessions", { after, limit, signal })).json();
        return validateSessionPage(page, after, limit);
    }

    async createBranch(sessionId, command, signal) {
        const { branch_id, parent_branch_id, fork_event_id } = command ?? {};
        if (!validSessionId(sessionId) || !validBranchId(branch_id) || !validBranchId(parent_branch_id)
            || branch_id === parent_branch_id || !isForkEventId(fork_event_id)) {
            throw new Error("分支命令无效。");
        }
        const response = await this.#request(`/sessions/${segment(sessionId)}/branches`, {
            body: { branch_id, parent_branch_id, fork_event_id }, signal,
        });
        const receipt = await response.json();
        if (response.status !== 201 || receipt?.session_id !== sessionId || receipt.branch_id !== branch_id) {
            throw new Error("分支回执与原会话或分支不一致。");
        }
        return { session_id: sessionId, branch_id };
    }

    async pluginInventory(signal) {
        const body = await (await this.#request("/plugins", { signal })).json();
        signal?.throwIfAborted();
        if (!this.#token) throw new Error("客户端已断开。");
        return validatePluginInventory(body);
    }

    async pluginRuntime(pluginId, signal) {
        if (!validSegment(pluginId)) throw new Error("无效的插件标识。");
        const result = await (await this.#request(`/plugins/${segment(pluginId)}/runtime`, { signal })).json();
        if (result?.plugin_id !== pluginId || !validRevision(result.revision) || !hasPluginPins(result)
            || !validWorkerHealth(result) || !validWasiHealth(result)) {
            throw new Error("服务端返回了无效的插件修订状态。");
        }
        return result;
    }

    async pluginChange(pluginId, action, { expectedRevision, targetVersion, packageSha256, command, token, signal }) {
        const confirming = token !== undefined;
        if (!validSegment(pluginId) || !["upgrade", "rollback", "disable"].includes(action)
            || !validRevision(expectedRevision) || expectedRevision === Number.MAX_SAFE_INTEGER
            || !validSegment(targetVersion) || !validDigest(packageSha256)
            || !validSegment(command?.request_id) || !validSegment(command?.idempotency_key)
            || (confirming && !browserSecret(token))) {
            throw new Error("无效的插件操作参数或确认凭证。");
        }
        const response = await this.#request(`/plugins/${segment(pluginId)}/${action}`, {
            signal,
            body: {
                request_id: command.request_id, idempotency_key: command.idempotency_key,
                expected_revision: expectedRevision, target_version: targetVersion, package_sha256: packageSha256,
                ...(confirming ? { confirmation_token: token } : {}),
            },
        });
        const result = await response.json();
        const validStage = confirming
            ? result?.state === "applied" && hasPluginPins(result)
                && (action === "disable"
                    ? result.active_version === null && result.previous_version === targetVersion
                        && result.previous_package_sha256 === packageSha256
                    : result.active_version === targetVersion && result.active_package_sha256 === packageSha256)
            : result?.state === "confirmation_required" && browserSecret(result.confirmation_token)
                && Number.isSafeInteger(result.expires_at_unix_seconds) && result.expires_at_unix_seconds > 0
                && (result.requires_state_migration === undefined || typeof result.requires_state_migration === "boolean");
        if (response.status !== 202 || !validStage || result.plugin_id !== pluginId || result.action !== action
            || result.target_version !== targetVersion || result.package_sha256 !== packageSha256
            || result.revision !== expectedRevision + Number(confirming)) {
            throw new Error("服务端返回了无效的插件操作回执。");
        }
        return result;
    }

    async snapshot(sessionId, signal) {
        return (await this.#request(`/sessions/${segment(sessionId)}/snapshot`, { signal })).json();
    }

    async pendingApproval(sessionId, signal) {
        if (!validSegment(sessionId)) throw new Error("无效的会话标识。");
        const response = await this.#request(`/sessions/${segment(sessionId)}/approval`, { signal });
        const result = await response.json();
        if (response.status === 200 && result === null) return null;
        if (response.status !== 200 || result?.session_id !== sessionId || !runtimeApprovalId(result.approval_id)
            || !shortLabel(result.turn_id) || !validRevision(result.turn_state_version)
            || !Number.isSafeInteger(result.expires_at) || result.expires_at <= 0 || result.expires_at > 8_640_000_000_000
            || ![result.plugin_id, result.plugin_version, result.capability, result.action].every(shortLabel)
            || !["high", "critical"].includes(result.risk) || !validDigest(result.parameter_digest)
            || !Array.isArray(result.permissions) || result.permissions.length > 64
            || !result.permissions.every(shortLabel)) {
            throw new Error("服务端返回了无效的审批摘要。");
        }
        // 明确投影审批安全字段，服务端服务升级增加的字段不进入页面状态。
        const { approval_id, session_id, turn_id, turn_state_version, expires_at, plugin_id,
            plugin_version, capability, action, risk, permissions, parameter_digest } = result;
        return { approval_id, session_id, turn_id, turn_state_version, expires_at, plugin_id,
            plugin_version, capability, action, risk, permissions, parameter_digest };
    }

    async respondApproval(approval, decision, command, signal) {
        if (!runtimeApprovalId(approval?.approval_id) || !validRevision(approval.turn_state_version)
            || !["approved", "denied", "cancelled"].includes(decision)
            || !validSegment(command?.request_id) || !validSegment(command?.idempotency_key)) {
            throw new Error("无效的运行时审批决定。");
        }
        const { approval_id, turn_state_version } = approval;
        const response = await this.#request(`/approvals/${segment(approval_id)}/respond`, {
            signal,
            body: { request_id: command.request_id, idempotency_key: command.idempotency_key,
                approval_id, turn_state_version, decision },
        });
        const result = await response.json();
        if (response.status !== 202 || result?.approval_id !== approval_id || result.state !== "resolved") {
            throw new Error("服务端返回了无效的审批回执。");
        }
        return { approval_id, state: result.state };
    }

    async sessionArtifacts(sessionId, after, signal) {
        if (!validSessionId(sessionId) || (after != null && !validArtifactId(after))) {
            throw new Error("会话产物索引无效。");
        }
        const response = await this.#request(`/sessions/${segment(sessionId)}/artifacts`, {
            after, signal, boundedError: true,
        });
        const page = await readArtifactJson(response, signal);
        signal?.throwIfAborted();
        if (!this.#token) throw new Error("客户端已断开。");
        return validateArtifactPage(page, after);
    }

    async sessionArtifact(sessionId, entry, signal) {
        if (!validSessionId(sessionId) || !validArtifact(entry)) throw new Error("会话产物标识无效。");
        const selected = { artifact_id: entry.artifact_id, content_digest: entry.content_digest };
        const response = await this.#request(`/sessions/${segment(sessionId)}/artifacts/${selected.artifact_id}`, {
            signal, accept: "text/plain", boundedError: true,
        });
        const content = await readArtifact(response, selected, signal);
        if (!this.#token) throw new Error("客户端已断开。");
        return content;
    }

    async sessionBackup(sessionId, signal) {
        if (!validSegment(sessionId)) throw new Error("无效的会话标识。");
        const backup = await (await this.#request(`/sessions/${segment(sessionId)}/backup`, { signal })).json();
        if (!isSessionCursor(backup?.recoverable_cursor, sessionId)
            || !isSessionCursor(backup?.current_cursor, sessionId) || !hasValidBackupWindow(backup, sessionId)) {
            throw new Error("服务端返回了无效的备份状态。");
        }
        return backup;
    }

    async sessionLifecycle(sessionId, action, stateVersion, command, signal) {
        if (!validSegment(sessionId) || !["archive", "restore"].includes(action)) {
            throw new Error("无效的会话操作。");
        }
        if (!Number.isSafeInteger(stateVersion) || stateVersion < 0 || stateVersion === Number.MAX_SAFE_INTEGER) {
            throw new Error("缺少有效的会话状态版本。");
        }
        const result = await (await this.#request(`/sessions/${segment(sessionId)}/${action}`, {
            signal,
            body: {
                request_id: command.request_id, idempotency_key: command.idempotency_key,
                state_version: stateVersion,
            },
        })).json();
        const expected = action === "archive" ? "Archived" : "Active";
        if (result?.session_id !== sessionId || result.state !== expected || result.state_version !== stateVersion + 1) {
            throw new Error("服务端返回了无效的会话操作回执。");
        }
        return result;
    }

    async sessionDeletion(sessionId, stateVersion, command, token, signal) {
        if (!validSegment(sessionId) || !Number.isSafeInteger(stateVersion)
            || stateVersion < 0 || stateVersion === Number.MAX_SAFE_INTEGER
            || (token !== undefined && !browserSecret(token))) {
            throw new Error("删除确认或会话版本无效。");
        }
        const confirming = token !== undefined;
        const result = await (await this.#request(`/sessions/${segment(sessionId)}/delete`, {
            signal,
            body: {
                request_id: command.request_id, idempotency_key: command.idempotency_key,
                state_version: stateVersion,
                ...(confirming ? { confirmation_token: token } : {}),
            },
        })).json();
        if (result?.session_id !== sessionId || result.state !== (confirming ? "Deleted" : "confirmation_required")
            || result.state_version !== stateVersion + Number(confirming)
            || (!confirming && (!browserSecret(result.confirmation_token)
                || !Number.isSafeInteger(result.expires_at_unix_seconds) || result.expires_at_unix_seconds < 1))) {
            throw new Error("服务端返回了无效的会话删除回执。");
        }
        return result;
    }

    async sessionExport(sessionId, version, command, token, signal) {
        const confirming = token !== undefined;
        if (!validSegment(sessionId) || !Number.isSafeInteger(version) || version < 0
            || (confirming && !browserSecret(token))) throw new Error("导出确认或会话版本无效。");
        const response = await this.#request(`/sessions/${segment(sessionId)}/export`, {
            signal,
            body: { ...command, state_version: version, ...(confirming ? { confirmation_token: token } : {}) },
        });
        const receipt = await response.json();
        if (response.status !== 202 || receipt?.session_id !== sessionId || receipt.state_version !== version
            || receipt.state !== (confirming ? "ready" : "confirmation_required")
            || !Number.isSafeInteger(receipt.expires_at_unix_seconds) || receipt.expires_at_unix_seconds < 1
            || (confirming ? !browserSecret(receipt.export_id) || !validExportSize(receipt.size_bytes)
                : !browserSecret(receipt.confirmation_token))) {
            throw new Error("服务端返回了无效的会话导出回执。");
        }
        return receipt;
    }

    async downloadSessionExport(sessionId, receipt, signal) {
        const { export_id: handle, size_bytes: size } = receipt;
        if (!validSegment(sessionId) || receipt.session_id !== sessionId
            || !browserSecret(handle) || !validExportSize(size)) throw new Error("无效的导出句柄。");
        // 下载地址只由已绑定的会话和句柄构造，凭据仅发送到同源 API。
        const response = await this.#request(`/sessions/${segment(sessionId)}/exports/${handle}`, {
            signal, accept: "application/zip",
        });
        if (response.status !== 200 || response.headers.get("Content-Type") !== "application/zip" || !response.body) {
            throw new Error("服务端返回了无效的会话 ZIP。");
        }
        const reader = response.body.getReader();
        const bytes = new Uint8Array(size);
        let length = 0;
        try {
            for (;;) {
                const { done, value } = await reader.read();
                if (done) break;
                if (length + value.length > size) {
                    await reader.cancel();
                    throw new Error("服务端返回了无效的 ZIP 长度。");
                }
                bytes.set(value, length);
                length += value.length;
            }
        } finally {
            reader.releaseLock();
        }
        if (length !== size) throw new Error("服务端返回了无效的 ZIP 长度。");
        if (length < 4 || new DataView(bytes.buffer).getUint32(0) !== 0x504b0304) {
            throw new Error("服务端返回了无效的 ZIP 格式。");
        }
        return new Blob([bytes], { type: "application/zip" });
    }

    async diagnosticExport(command, token, signal) {
        const confirming = token !== undefined;
        if (confirming && !isDiagnosticToken(token)) throw new Error("诊断包确认令牌无效。");
        const { request_id, idempotency_key } = command;
        const response = await this.#request("/diagnostics/export", {
            signal,
            body: { request_id, idempotency_key, ...(confirming ? { confirmation_token: token } : {}) },
        });
        const receipt = await response.json();
        if (response.status !== 202 || !isDiagnosticReceipt(receipt, confirming)) {
            throw new Error("服务端返回了无效的诊断包回执。");
        }
        return receipt;
    }

    async downloadDiagnosticExport(receipt, signal) {
        if (!isDiagnosticReceipt(receipt, true)) throw new Error("无效的诊断包下载回执。");
        // 回执路径仅做一致性校验，HTTP 请求始终由已核验的标识构造。
        const path = diagnosticDownloadPath(receipt).slice("/api/v1".length);
        const response = await this.#request(path, { signal, accept: "application/zip" });
        return verifiedDiagnosticArchive(response, receipt, signal);
    }

    async getMessage(sessionId, messageId, signal) {
        if (![sessionId, messageId].every(validSegment)) throw new Error("无效的消息标识。");
        const message = await (await this.#request(
            `/sessions/${segment(sessionId)}/messages/${segment(messageId)}`, { signal },
        )).json();
        if (message?.session_id !== sessionId || message.message_id !== messageId
            || typeof message.turn_id !== "string" || !message.turn_id
            || typeof message.text !== "string") {
            throw new Error("服务端返回了无效的消息。");
        }
        return message;
    }

    async createSession(title, command, signal) {
        return (await this.#request("/sessions", {
            signal,
            body: { ...command, title, workspace_id: "workspace-local", config_profile: "default" },
        })).json();
    }

    async submitTurn(sessionId, input, command, signal, branch) {
        if (branch && (branch.session_id !== sessionId || !validBranchId(branch.branch_id))) {
            throw new Error("提交分支不属于当前会话。");
        }
        const body = { ...command, input, client_capabilities: ["sse"] };
        if (branch) body.branch_id = branch.branch_id;
        return (await this.#request(`/sessions/${segment(sessionId)}/turns`, {
            signal, body,
        })).json();
    }

    /** Submit a prompt to the V2 runtime loop; returns the v2 receipt, not a Turn. */
    async submitPrompt(sessionId, promptText, signal) {
        if (!validSegment(sessionId) || typeof promptText !== "string" || !promptText.trim()) {
            throw new Error("无效的 prompt 提交。");
        }
        const receipt = await (await this.#request(`/session/${segment(sessionId)}/prompt_async`, {
            apiVersion: 2,
            signal,
            body: { parts: [{ type: "text", text: promptText }] },
        })).json();
        return validatePromptReceipt(receipt, sessionId);
    }

    /** Stop the session's current Run; queued submissions continue afterwards. */
    async abortSession(sessionId, signal) {
        if (!validSegment(sessionId)) throw new Error("无效的会话标识。");
        const accepted = await (await this.#request(`/session/${segment(sessionId)}/abort`, {
            apiVersion: 2,
            signal,
            body: {},
        })).json();
        if (typeof accepted !== "boolean") throw new Error("服务端返回了无效的中止结果。");
        return accepted;
    }

    async cancelTurn(turnId, stateVersion, reason, command, signal) {
        if (!Number.isSafeInteger(stateVersion) || stateVersion < 0) {
            throw new Error("缺少有效的 Turn 状态版本。");
        }
        return (await this.#request(`/turns/${segment(turnId)}/cancel`, {
            signal, body: { ...command, reason, state_version: stateVersion },
        })).json();
    }

    async resumeTurn(turnId, stateVersion, command, signal) {
        if (!validSessionId(turnId) || !validRevision(stateVersion) || stateVersion > Number.MAX_SAFE_INTEGER - 2
            || !shortLabel(command?.request_id) || !shortLabel(command?.idempotency_key)) {
            throw new Error("无效的 Turn 恢复命令。");
        }
        const response = await this.#request(`/turns/${segment(turnId)}/resume`, {
            signal, body: { request_id: command.request_id, idempotency_key: command.idempotency_key, state_version: stateVersion },
        });
        const receipt = await response.json();
        if (response.status !== 202 || receipt?.turn_id !== turnId || receipt.state !== "Running"
            || !validRevision(receipt.state_version) || receipt.state_version <= stateVersion) {
            throw new Error("服务端返回了无效的 Turn 恢复回执。");
        }
        return { turn_id: turnId, state: receipt.state, state_version: receipt.state_version };
    }

    async websocketEvents(sessionId, cursor, signal) {
        if (!this.#csrfToken) throw new Error("WebSocket 事件需要已兑换的浏览器凭据。");
        if (typeof WebSocket !== "function") throw new Error("浏览器不支持 WebSocket 事件。");
        if (!validSessionId(sessionId) || (cursor != null && !isSessionCursor(cursor, sessionId))) {
            throw new Error("无效的 WebSocket 会话或游标。");
        }
        const active = signal ? AbortSignal.any([signal, this.#socketLifetime.signal]) : this.#socketLifetime.signal;
        active.throwIfAborted();
        const request = AbortSignal.any([active, AbortSignal.timeout(5_000)]);
        let response;
        try {
            response = await this.#request(`/sessions/${segment(sessionId)}/events/ws-ticket`, {
                signal: request, body: {}, boundedError: true,
            });
        } catch (error) {
            request.throwIfAborted();
            // 保留鉴权和会话恢复的状态码，不将票据接口的错误正文显示到界面。
            if (error instanceof ApiError) {
                throw new ApiError(error.status, { code: error.code,
                    ...(error.retryable || error.explicitlyNonRetryable ? { retryable: error.retryable } : {}),
                });
            }
            throw new Error("无法领取 WebSocket 票据。");
        }
        const data = await readArtifactJson(response, request).catch(() => null);
        request.throwIfAborted();
        if (response.status !== 200 || typeof data?.ticket !== "string" || data.ticket.length !== 64
            || !/^[0-9a-f]+$/.test(data.ticket)) {
            throw new Error("服务端返回了无效的 WebSocket 票据。");
        }
        return openBrowserEvents(browserSocketPath(sessionId, cursor), data.ticket, active);
    }

    async events(sessionId, cursor, signal) {
        if (!validSessionId(sessionId) || (cursor != null && !/^evt_[0-9a-f]{32}_(0|[1-9][0-9]*)$/.test(cursor))) {
            throw new Error("无效的事件总线范围或游标。");
        }
        const response = await this.#request("/event", {
            signal, sessionId, lastEventId: cursor, streaming: true,
        });
        if (!response.body || !/^text\/event-stream(?:\s*;|\s*$)/i.test(response.headers.get("content-type") ?? "")) {
            await response.body?.cancel();
            throw new Error("服务端未提供事件流。");
        }
        return response.body;
    }

    async eventSnapshot(sessionId, signal) {
        if (!validSessionId(sessionId)) throw new Error("无效的会话。");
        return (await this.#request("/event/snapshot", { sessionId, signal })).json();
    }

    async eventPage(sessionId, cursor, signal) {
        return (await this.#request(`/sessions/${segment(sessionId)}/events`, {
            signal, cursor, limit: 100,
        })).json();
    }
}
