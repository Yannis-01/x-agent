// SSE 帧解析、会话投影和断线续订。

import { ApiError } from "./api.mjs";
import { isPreviewSignal, LivePreview } from "./live-preview.mjs";
import { SessionBranches } from "./branches.mjs";
import { socketEvent } from "./websocket-events.mjs";
import { EventBusDecoder } from "./bus-events.mjs";

const DISPLAY_LIMIT = 100;
const OUTPUT_LIMIT = 20;
const FRAME_LIMIT = 2 * 1024 * 1024;
const terminalTurnStates = new Set(["Cancelled", "Completed", "Failed", "Submitted"]);
const inactivePreviewStates = new Set([...terminalTurnStates, "WaitingApproval", "Suspended", "Reconcile"]);
const approvalEvents = new Set(["ApprovalRequested", "ApprovalResolved", "TurnApprovalResumed",
    "TurnApprovalDenied", "TurnApprovalExpired", "TurnApprovalCancelled"]);
const recoveryStates = new Set(["RecoveryError", "Recovering"]);
const recoveryReasons = {
    event_sequence_gap: "事件序号不连续",
    event_version_incompatible: "事件版本不兼容",
    event_payload_invalid: "事件格式无效",
    event_payload_digest_mismatch: "事件完整性校验失败",
    snapshot_invalid: "快照格式无效",
    snapshot_schema_incompatible: "快照版本不兼容",
    snapshot_digest_mismatch: "快照完整性校验失败",
};

export function sessionRecoverySummary(recovery) {
    return Object.hasOwn(recoveryReasons, recovery?.issueCode)
        ? recoveryReasons[recovery.issueCode] : "会话回放完整性待复核";
}

export function sessionRecoveryConflict(error) {
    return error instanceof ApiError && error.status === 409 && error.code === "session_recovery_required";
}

export async function* decodeEvents(stream) {
    const reader = stream.getReader();
    const decoder = new TextDecoder();
    let remainder = "";
    let data = [];
    let frameSize = 0;
    let type = "message";
    let id = "";
    let hasId = false;
    try {
        for (;;) {
            const { done, value } = await reader.read();
            remainder += done ? decoder.decode() : decoder.decode(value, { stream: true });
            let lineEnding;
            while ((lineEnding = /[\r\n]/.exec(remainder))) {
                const index = lineEnding.index;
                if (!done && remainder[index] === "\r" && index === remainder.length - 1) break;
                const line = remainder.slice(0, index);
                const width = remainder.slice(index, index + 2) === "\r\n" ? 2 : 1;
                remainder = remainder.slice(index + width);
                frameSize += line.length + width;
                if (frameSize > FRAME_LIMIT) throw new Error("事件帧过大。");
                if (line === "") {
                    if (data.length) yield Object.defineProperty({ id, type, data: data.join("\n") }, "hasId", { value: hasId });
                    data = [];
                    frameSize = 0;
                    type = "message";
                    hasId = false;
                    continue;
                }
                if (line.startsWith(":")) continue;
                const separator = line.indexOf(":");
                const name = separator < 0 ? line : line.slice(0, separator);
                const field = separator < 0 ? "" : line.slice(separator + 1).replace(/^ /, "");
                if (name === "data") data.push(field);
                if (name === "event") type = field || "message";
                if (name === "id" && !field.includes("\0")) { id = field; hasId = true; }
            }
            if (remainder.length + frameSize > FRAME_LIMIT) throw new Error("事件帧过大。");
            if (done) break;
        }
    } finally {
        // 切换会话、主动断开和解析失败必须释放实际网络流。
        await reader.cancel().catch(() => {});
        reader.releaseLock();
    }
}

function position(value) {
    return Number.isSafeInteger(value) && value >= 0;
}

export class EventGap extends Error {}

function payloadOf(event) {
    if (event.payload !== undefined) return event.payload;
    return event.payload_json ? JSON.parse(event.payload_json) : null;
}

export class SessionProjection {
    #approvalCheckpoints = new Set();

    constructor(sessionId) {
        this.sessionId = sessionId;
        this.sequence = 0;
        this.approvalSequence = 0;
        this.branches = new SessionBranches(sessionId);
        this.branchCreatedSequence = 0;
        this.turns = new Map();
        this.outputs = new Map();
        this.events = [];
        this.live = new LivePreview();
    }

    get cursor() {
        return this.sequence ? `${this.sessionId}:${this.sequence}` : undefined;
    }

    get liveDrafts() {
        return this.live.drafts;
    }

    clearLive() {
        return this.live.clear();
    }

    get recoveryBlocked() {
        return this.recovery !== undefined;
    }

    requireRecovery(state = "RecoveryError", value) {
        const revision = position(value?.revision) ? value.revision : undefined;
        if (this.recovery?.revision !== undefined && (revision ?? -1) <= this.recovery.revision) return;
        const issueCode = typeof value?.issue_code === "string" && Object.hasOwn(recoveryReasons, value.issue_code)
            ? value.issue_code : undefined;
        const sequence = position(value?.sequence) ? value.sequence : null;
        this.recovery = { state, revision, issueCode, sequence };
        // 隔离优先于会话原游标。清除已读取的业务投影，重新打开时再读取已验证快照。
        this.sequence = 0;
        this.approvalSequence = 0;
        this.branchCreatedSequence = 0;
        this.branches = new SessionBranches(this.sessionId);
        this.turns.clear();
        this.#approvalCheckpoints.clear();
        this.outputs.clear();
        this.events = [];
        this.clearLive();
        if (this.snapshot) this.snapshot = { session_id: this.sessionId, last_sequence: 0 };
    }

    get acceptsTurns() {
        return Boolean(this.snapshot && !this.recoveryBlocked && ["Active", "Idle"].includes(this.sessionState?.state));
    }

    get lifecycleAction() {
        if (!this.snapshot || this.recoveryBlocked || this.sessionState?.state_version === Number.MAX_SAFE_INTEGER) return;
        if (this.sessionState?.state === "Archived") return "restore";
        if (this.acceptsTurns && Array.from(this.turns.values()).every(turn => terminalTurnStates.has(turn.state))) {
            return "archive";
        }
    }

    canResumeTurn(turnId) {
        const turn = this.turns.get(turnId);
        if (!this.acceptsTurns || !turn || turn.state_version > Number.MAX_SAFE_INTEGER - 2
            || this.#approvalCheckpoints.has(turnId)) return false;
        if (turn.state === "Suspended") return true;
        return turn.state === "Failed"
            && Array.from(this.turns.values()).every(candidate => terminalTurnStates.has(candidate.state));
    }

    recordSession(value) {
        if (this.recoveryBlocked || value.session_id !== this.sessionId || typeof value.state !== "string" || !value.state
            || !position(value.state_version) || (this.sessionState?.state_version ?? -1) >= value.state_version) {
            return false;
        }
        this.sessionState = { state: value.state, state_version: value.state_version };
        return true;
    }

    observeRecovery(snapshot) {
        if (snapshot?.session_id !== this.sessionId) throw new Error("恢复摘要不属于当前会话。");
        const recovery = snapshot.recovery;
        const state = recoveryStates.has(snapshot.state) ? snapshot.state : recovery?.state;
        if (recoveryStates.has(state) || (recovery != null && state !== "Active")) {
            this.requireRecovery(recoveryStates.has(state) ? state : "RecoveryError",
                recovery?.state === state ? recovery : undefined);
            this.snapshot = { session_id: this.sessionId, last_sequence: 0 };
        }
        return this.recoveryBlocked;
    }

    restore(snapshot, reset = false) {
        if (snapshot?.session_id !== this.sessionId || !position(snapshot.last_sequence)) {
            throw new Error("服务端返回了无效的会话快照。");
        }
        if (this.observeRecovery(snapshot)) return true;
        const branches = reset ? new SessionBranches(this.sessionId) : this.branches;
        branches.restore(snapshot);
        // 快照落后于已处理游标时，继续使用现有投影，防止界面退回旧状态。
        if (!reset && snapshot.last_sequence < this.sequence) {
            // 会话版本来自最新主记录，可独立于已捕获的快照游标推进。
            this.recordSession(snapshot);
            return false;
        }
        const content = snapshot.snapshot_json ? JSON.parse(snapshot.snapshot_json) : {};
        if (reset) {
            // 恢复点可能早于本地版本，清除旧基线再应用权威快照。
            this.sessionState = undefined;
            this.branches = branches;
            this.branchCreatedSequence = 0;
            this.clearLive();
        }
        if (reset || snapshot.last_sequence > this.sequence || !this.snapshot) {
            this.events = [];
            this.turns.clear();
            this.#approvalCheckpoints.clear();
            this.outputs.clear();
            this.sequence = snapshot.last_sequence;
            this.approvalSequence = 0;
            for (const turn of content.active_turns ?? []) this.recordTurn(turn);
            for (const message of content.messages ?? []) {
                if (message.role === "assistant") this.recordOutput(message.message_id, message.turn_id);
            }
        }
        this.snapshot = snapshot;
        this.recordSession(snapshot);
        return true;
    }

    accept(event) {
        if (this.recoveryBlocked) return false;
        if (event.session_id !== this.sessionId) throw new Error("事件不属于当前会话。");
        if (isPreviewSignal(event)) {
            const turn = this.turns.get(event.turn_id);
            if (inactivePreviewStates.has(turn?.state)) return false;
            return this.live.accept(event, payloadOf(event), turn?.state_version);
        }
        let payload;
        if (event.durability === "durable") {
            if (!position(event.sequence) || event.cursor !== `${this.sessionId}:${event.sequence}`) {
                throw new EventGap("持久游标与事件序号不一致。");
            }
            if (event.sequence <= this.sequence) return false;
            if (event.sequence !== this.sequence + 1) throw new EventGap("持久事件顺序不连续。");
            payload = payloadOf(event);
            if (event.turn_id && payload && payload.turn_id !== undefined && payload.turn_id !== event.turn_id) {
                throw new Error("事件包含不同的 Turn 标识。");
            }
            if (event.turn_id && payload) this.recordTurn({ ...payload, turn_id: event.turn_id },
                event.event_type === "TurnApprovalExpired");
            if (event.event_type === "TurnCompleted") {
                this.recordOutput(payload?.output_message_id, event.turn_id);
                this.liveDrafts.delete(event.turn_id);
            }
            if (approvalEvents.has(event.event_type)) this.approvalSequence = event.sequence;
            if (event.event_type === "BranchCreated") {
                this.branchCreatedSequence = Math.max(this.branchCreatedSequence, event.sequence);
            }
            if (event.event_type === "SessionArchived" || event.event_type === "SessionRestored") {
                const expected = event.event_type === "SessionArchived" ? "Archived" : "Active";
                if (payload?.state !== expected || !position(payload.state_version)) {
                    throw new EventGap("会话状态事件无效。");
                }
                this.recordSession({ ...payload, session_id: event.session_id });
            }
            this.sequence = event.sequence;
        } else if (event.durability !== "transient") {
            return false;
        } else {
            payload = payloadOf(event);
        }
        // 审批正文在独立、限定字段的接口显示，事件视图不提取其扩展文本字段。
        const snippet = approvalEvents.has(event.event_type) ? undefined : payload?.text_delta ?? payload?.text;
        this.events.push({
            event_type: event.event_type, turn_id: event.turn_id, occurred_at: event.occurred_at,
            text: typeof snippet === "string" ? snippet.slice(0, 4_000) : undefined,
        });
        if (this.events.length > DISPLAY_LIMIT) this.events.shift();
        return true;
    }

    recordOutput(messageId, turnId) {
        if (this.recoveryBlocked) return;
        if (typeof messageId !== "string" || !messageId || typeof turnId !== "string" || !turnId) return;
        this.outputs.set(messageId, turnId);
        if (this.outputs.size > OUTPUT_LIMIT) this.outputs.delete(this.outputs.keys().next().value);
    }

    recordTurn(turn, approvalExpired = false) {
        if (this.recoveryBlocked) return;
        const { turn_id, state, state_version } = turn;
        if (typeof turn_id !== "string" || typeof state !== "string" || !position(state_version)) return;
        if ((this.turns.get(turn_id)?.state_version ?? -1) >= state_version) return;
        // 快照中的检查点及过期事实只影响恢复权限，不保留检查点凭据或正文。
        if (state === "WaitingApproval" || (state === "Suspended" && (approvalExpired || turn.checkpoint_id))) {
            this.#approvalCheckpoints.add(turn_id);
        } else if (state !== "Suspended") {
            this.#approvalCheckpoints.delete(turn_id);
        }
        this.turns.set(turn_id, { turn_id, state, state_version });
        if (inactivePreviewStates.has(state)) this.liveDrafts.delete(turn_id);
        if (this.turns.size > DISPLAY_LIMIT) {
            for (const [id, entry] of this.turns) {
                if (terminalTurnStates.has(entry.state)) {
                    this.turns.delete(id);
                    this.#approvalCheckpoints.delete(id);
                    break;
                }
            }
        }
    }
}

function delay(milliseconds, signal) {
    return new Promise(resolve => {
        const done = () => {
            clearTimeout(timer);
            signal?.removeEventListener("abort", done);
            resolve();
        };
        const timer = setTimeout(done, milliseconds);
        if (signal?.aborted) done();
        else signal?.addEventListener("abort", done, { once: true });
    });
}

async function readPages(api, projection, signal, state, update) {
    state("正在轮询", "http");
    // 与流订阅使用同一投影和游标，只有暂时读完才等待。
    while (!signal?.aborted && !projection.recoveryBlocked) {
        const previous = projection.sequence;
        const page = await api.eventPage(projection.sessionId, projection.cursor, signal);
        if (signal?.aborted) return;
        if (page.session_id !== projection.sessionId || !Array.isArray(page.events)) {
            throw new Error("服务端返回了无效的事件页。");
        }
        for (const event of page.events) {
            if (event.durability === "transient") throw new EventGap("持久事件页包含实时信号。");
            projection.accept(event);
        }
        if (page.has_more && projection.sequence === previous) {
            throw new EventGap("分页游标未推进。");
        }
        if (projection.sequence > previous) update();
        if (!page.has_more) await delay(500, signal);
    }
}

export async function refreshSessionRecovery(api, projection, signal, update, state) {
    const announce = () => {
        update();
        state(projection.recovery.state === "Recovering" ? "恢复中" : "待恢复");
    };
    if (projection.recoveryBlocked || signal?.aborted) return;
    projection.requireRecovery();
    announce();
    try {
        const snapshot = await api.snapshot(projection.sessionId, signal);
        if (signal?.aborted) return;
        projection.restore(snapshot);
        announce();
    } catch (error) {
        if (!signal?.aborted && error instanceof ApiError && [401, 403, 404].includes(error.status)) {
            throw new ApiError(error.status);
        }
        // 已获知隔离时保持停写，即使刷新诊断摘要暂时失败。
    }
}

export async function followSession(api, projection, {
    signal,
    update = () => {},
    updatePreview = update,
    state = () => {},
    retry = delay,
    streaming = true,
    websocket = false,
} = {}) {
    if (streaming && !websocket) {
        return followBusSession(api, projection, { signal, update, updatePreview, state, retry });
    }
    let reset = false;
    let replacement;
    let backoff = 500;
    let useFallback = false;
    function accept(event) {
        if (projection.accept(event)) {
            backoff = 500;
            if (isPreviewSignal(event)) updatePreview();
            else update();
        }
    }
    while (!signal?.aborted && !projection.recoveryBlocked) {
        let socketAttempt = false;
        let subscriptionAttempt = false;
        try {
            state("连接中");
            const snapshot = replacement ?? await api.snapshot(projection.sessionId, signal);
            replacement = undefined;
            if (signal?.aborted) return;
            projection.restore(snapshot, reset);
            reset = false;
            update();
            // 已隔离的会话保留状态视图，恢复操作由受信任本机运维完成。
            if (projection.recoveryBlocked) {
                state(projection.recovery.state === "Recovering" ? "恢复中" : "待恢复");
                return;
            }
            subscriptionAttempt = true;
            if (websocket && !useFallback) {
                socketAttempt = true;
                const source = await api.websocketEvents(projection.sessionId, projection.cursor, signal);
                if (signal?.aborted) return;
                state("已订阅", "websocket");
                let received = false;
                for await (const text of source) {
                    if (signal?.aborted) return;
                    accept(socketEvent(text, projection.sessionId));
                    received = true;
                    if (signal?.aborted) return;
                }
                if (!received) {
                    useFallback = true;
                    continue;
                }
            } else if (!streaming) {
                useFallback = false;
                await readPages(api, projection, signal, state, update);
                return;
            } else {
                return await followBusSession(api, projection, { signal, update, updatePreview, state, retry });
            }
        } catch (error) {
            if (signal?.aborted) return;
            if (sessionRecoveryConflict(error)) {
                await refreshSessionRecovery(api, projection, signal, update, state);
                return;
            }
            if (subscriptionAttempt && error instanceof ApiError) {
                replacement = error.cursorRecoverySnapshot(projection.sessionId);
            }
            if (replacement) {
                // 错误中的新游标来自这份快照，必须一起替换旧会话投影。
                reset = true;
                useFallback = socketAttempt;
            } else if (socketAttempt && !(error instanceof ApiError && error.status === 401)) {
                // 票据/握手失败或流格式不明时，保留已确认的持久游标，先重读快照再降级。
                useFallback = true;
                continue;
            }
            if (error instanceof ApiError && ([401, 403, 404].includes(error.status)
                || (!error.retryable && error.status < 500 && ![400, 409, 429].includes(error.status)))) {
                throw error;
            }
            if (error instanceof EventGap || (error instanceof ApiError && [400, 409].includes(error.status))) {
                reset = true;
            }
        } finally {
            if (projection.clearLive() && !signal?.aborted) updatePreview();
        }
        if (signal?.aborted || projection.recoveryBlocked) return;
        state("等待重连");
        await retry(backoff, signal);
        backoff = Math.min(backoff * 2, 15_000);
    }
}

async function followBusSession(api, projection, { signal, update, updatePreview, state, retry }) {
    let backoff = 500;
    while (!signal?.aborted && !projection.recoveryBlocked) {
        let source;
        try {
            state("连接中");
            const diagnostic = await api.snapshot(projection.sessionId, signal);
            if (projection.observeRecovery(diagnostic)) { update(); state("待恢复"); return; }
            source = await api.events(projection.sessionId, undefined, signal);
            if (signal?.aborted) return;
            const snapshot = await api.eventSnapshot(projection.sessionId, signal);
            const decoder = new EventBusDecoder(projection.sessionId, snapshot);
            if (signal?.aborted) return;
            projection.restore(decoder.snapshot, true);
            update();
            if (projection.recoveryBlocked) { state("待恢复"); return; }
            state("已订阅", "sse");
            for await (const frame of decodeEvents(source)) {
                if (signal?.aborted) return;
                const event = decoder.decode(frame);
                if (event && projection.accept(event)) {
                    backoff = 500;
                    if (isPreviewSignal(event)) updatePreview(); else update();
                }
            }
        } catch (error) {
            if (signal?.aborted) return;
            if (error instanceof ApiError && [401, 403, 404].includes(error.status)) throw error;
            if (sessionRecoveryConflict(error)) {
                await refreshSessionRecovery(api, projection, signal, update, state);
                return;
            }
        } finally {
            if (source && !source.locked) await source.cancel().catch(() => {});
            if (projection.clearLive() && !signal?.aborted) updatePreview();
        }
        if (signal?.aborted || projection.recoveryBlocked) return;
        state("等待重连");
        await retry(backoff, signal);
        backoff = Math.min(backoff * 2, 15000);
    }
}
