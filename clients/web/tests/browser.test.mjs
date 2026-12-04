// 可选的 Chromium 端到端测试。在独立临时浏览器配置中连接回环模拟服务。
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { once } from "node:events";
import { mkdtemp, readFile, readdir, realpath, rm, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { setTimeout as pause } from "node:timers/promises";
import { test } from "node:test";
import assert from "node:assert/strict";
import { ApiClient } from "../api.mjs";
import { createPrivateFixtureDirectory } from "./fixtures/private-directory.mjs";

const browser = process.env.CODEAGENT_TEST_CHROME;
const serverBinary = process.env.CODEAGENT_TEST_SERVER;
const token = "disposable-local-token";
const browserNonce = "a".repeat(64);
const browserToken = "b".repeat(64);
const browserProof = "c".repeat(64);
const replyText = "<strong>纯文本答复</strong>\n下一行";
const noteText = "browser-approval-fixture-private-note\n<img src=x onerror=alert(1)>\n保留换行";
const noteReceipt = "已保存测试产物";
const backupCompletedAt = 1_700_000_000;
const retentionEndsAt = 1_806_537_600;
const uncoveredStart = 1_700_000_001_001;
const uncoveredEnd = 1_700_000_001_003;
const pluginOldDigest = "1".repeat(64);
const pluginNewDigest = "2".repeat(64);
const fixturePluginPackage = (version, package_sha256) => {
    const identity = { plugin_id: "fixture.worker", publisher_id: "fixture-publisher",
        key_id: "fixture-key", runtime_kind: "worker", target_platforms: ["windows-x86_64"], artifact_sha256: package_sha256 };
    return {
        receipt: { ...identity, receipt_version: 1, source: "local_signed_zip", version, package_sha256,
            manifest_sha256: package_sha256, signature_sha256: package_sha256 },
        manifest: { ...identity, manifest_version: 1, plugin_version: version, replace_policy: "allowlisted" },
    };
};
const assets = new Map([
    ["/ui", ["index.html", "text/html; charset=utf-8"]],
    ["/ui/styles.css", ["styles.css", "text/css; charset=utf-8"]],
    ["/ui/main.mjs", ["main.mjs", "text/javascript; charset=utf-8"]],
    ["/ui/prompt-activity.mjs", ["prompt-activity.mjs", "text/javascript; charset=utf-8"]],
    ["/ui/api.mjs", ["api.mjs", "text/javascript; charset=utf-8"]],
    ["/ui/events.mjs", ["events.mjs", "text/javascript; charset=utf-8"]],
    ["/ui/websocket-events.mjs", ["websocket-events.mjs", "text/javascript; charset=utf-8"]],
    ["/ui/live-preview.mjs", ["live-preview.mjs", "text/javascript; charset=utf-8"]],
    ["/ui/plugins.mjs", ["plugins.mjs", "text/javascript; charset=utf-8"]],
    ["/ui/plugin-inventory.mjs", ["plugin-inventory.mjs", "text/javascript; charset=utf-8"]],
    ["/ui/approvals.mjs", ["approvals.mjs", "text/javascript; charset=utf-8"]],
    ["/ui/artifacts.mjs", ["artifacts.mjs", "text/javascript; charset=utf-8"]],
    ["/ui/diagnostics.mjs", ["diagnostics.mjs", "text/javascript; charset=utf-8"]],
    ["/ui/backup.mjs", ["backup.mjs", "text/javascript; charset=utf-8"]],
    ["/ui/session-catalog.mjs", ["session-catalog.mjs", "text/javascript; charset=utf-8"]],
    ["/ui/branches.mjs", ["branches.mjs", "text/javascript; charset=utf-8"]],
    ["/ui/commands.mjs", ["commands.mjs", "text/javascript; charset=utf-8"]],
    ["/ui/status-observation.mjs", ["status-observation.mjs", "text/javascript; charset=utf-8"]],
    ["/ui/health-check.mjs", ["health-check.mjs", "text/javascript; charset=utf-8"]],
    ["/ui/notifications.mjs", ["notifications.mjs", "text/javascript; charset=utf-8"]],
    ["/ui/maintenance-view.mjs", ["maintenance-view.mjs", "text/javascript; charset=utf-8"]],
]);

async function jsonInput(request) {
    let body = "";
    for await (const part of request) body += part;
    return JSON.parse(body);
}

function reply(response, status, data) {
    response.writeHead(status, { "content-type": "application/json" });
    response.end(JSON.stringify(data));
}

async function mockRuntime(bootstrap, { maintenanceView, sessionRecovery, modelHealthFixture, promptAbort } = {}) {
    const commands = [];
    const aborts = [];
    const streams = new Set();
    const exchanges = [];
    const pluginChanges = [];
    let runtime = {
        plugin_id: "fixture.worker", revision: 7, active_version: "1.0.0",
        active_package_sha256: pluginOldDigest, previous_version: null, previous_package_sha256: null,
    };
    const bumpPluginRevision = () => { runtime.revision++; };
    let currentSequence = 0;
    let session = { session_id: "fixture-session", state: "Active", state_version: 0 };
    let pendingApproval;
    let approvalCounter = 0;
    let readOnly = false;
    let recoveryReads = 0;
    let quarantinedAttempts = 0;
    let primaryStorageFault = false;
    const enterMaintenance = (primaryFault = false) => {
        readOnly = true;
        primaryStorageFault = primaryFault;
    };
    const reopenPrimary = () => { readOnly = false; primaryStorageFault = false; };
    let conflict = bootstrap;
    const publish = (eventType, payload, turnId) => {
        currentSequence++;
        for (const subscriber of streams) {
            const cursor = `fixture-session:${currentSequence}`;
            subscriber.write(`id: ${cursor}\ndata: ${JSON.stringify({
                session_id: "fixture-session", event_id: `event-${currentSequence}`,
                event_type: eventType, sequence: currentSequence, cursor,
                turn_id: turnId, durability: "durable", payload_json: JSON.stringify(payload),
            })}\n\n`);
        }
    };
    const offerApproval = () => {
        const index = ++approvalCounter;
        const turn = { turn_id: `approval-fixture-turn-${index}`, state: "WaitingApproval", state_version: 3 };
        pendingApproval = {
            approval_id: `approval-turn-${index.toString(16).padStart(32, "0")}`,
            session_id: session.session_id, turn_id: turn.turn_id, turn_state_version: 3,
            plugin_id: "fixture.worker", plugin_version: "1.0.0", action: "save_note",
            capability: "executor.save_note", risk: "high", permissions: ["artifact:write"],
            parameter_digest: "f".repeat(64), expires_at: 2_000_000_000,
            parameters: { content: "mock-private-approval-text" },
        };
        publish("TurnWaitingApproval", turn, turn.turn_id);
        publish("ApprovalRequested", { text: "mock-private-approval-text" }, turn.turn_id);
    };
    const server = createServer(async (request, response) => {
        try {
            const { pathname, search } = new URL(request.url, "http://local");
            if (assets.has(pathname)) {
                const [file, type] = assets.get(pathname);
                const content = await readFile(new URL(`../${file}`, import.meta.url));
                response.writeHead(200, {
                    "content-type": type,
                    "content-security-policy": "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'",
                });
                response.end(content);
                return;
            }
            if (bootstrap && pathname === "/api/v1/auth/browser/redeem") {
                const body = await jsonInput(request);
                const origin = `http://${request.headers.host}`;
                exchanges.push({ body, method: request.method, origin: request.headers.origin, search });
                if (request.method !== "POST" || request.headers.origin !== origin
                    || request.headers.authorization || body.device_id !== "fixture-device"
                    || body.nonce !== browserNonce || exchanges.length !== 1) {
                    reply(response, 401, { detail: "兑换失败" });
                    return;
                }
                reply(response, 200, { token: browserToken, csrf_token: browserProof, expires_at: 2_000_000_000 });
                return;
            }
            if (request.headers.authorization !== `Bearer ${bootstrap ? browserToken : token}`) {
                reply(response, 401, { detail: "auth required" });
                return;
            }
            if (bootstrap && request.headers["x-codeagent-csrf"]
                !== (request.method === "POST" ? browserProof : undefined)) {
                reply(response, 403, { detail: "CSRF proof incorrect" });
                return;
            }
            if (pathname === "/api/v1/capabilities") {
                reply(response, 200, { protocol_version: "codeagent.v1", transports: ["http", "sse"],
                    features: ["session_catalog", ...(maintenanceView ? ["notification_inbox"] : []),
                        ...(promptAbort ? ["prompt_async", "session_abort"] : []),
                        ...(modelHealthFixture ? ["manual_health_check"] : [])] });
            } else if (promptAbort && pathname === "/api/v2/session/fixture-session/prompt_async") {
                assert.equal(request.method, "POST");
                assert.deepEqual(await jsonInput(request), { parts: [{ type: "text", text: "整理变更" }] });
                reply(response, 202, { session_id: "fixture-session", prompt_id: "run-1", message_id: "msg-1",
                    status: "started", workspace_id: "fixture-workspace" });
            } else if (promptAbort && pathname === "/api/v2/session/fixture-session/abort") {
                assert.equal(request.method, "POST");
                aborts.push(await jsonInput(request));
                reply(response, 200, true);
            } else if (pathname === "/api/v1/status/health-check" && modelHealthFixture) {
                assert.equal(request.method, "POST");
                assert.deepEqual(await jsonInput(request), {});
                reply(response, 200, {
                    process: "healthy", cordis: "healthy", sqlite: "healthy", external_dependencies: "not_checked",
                    model_dependency: "timed_out", plugins: [], plugins_truncated: false,
                });
            } else if (pathname === "/api/v1/sessions" && request.method === "GET") {
                const base = { workspace_id: "fixture-workspace", title: null, state: "Active", state_version: 0,
                    updated_at: "2026-11-23 00:00:00" };
                reply(response, 200, { sessions: [
                    { ...base, session_id: "fixture-session", retention_until: new Date(retentionEndsAt * 1_000).toISOString() },
                    { ...base, session_id: "old-session" },
                ], next_after: null });
            } else if (pathname === "/api/v1/status") {
                reply(response, 200, {
                    status: readOnly ? "maintenance" : "ready", active_sessions: 1,
                    ...(primaryStorageFault && { storage_fault: "critical_schema_missing" }),
                    last_successful_full_backup_unix_seconds: backupCompletedAt,
                    backup_retention_days: 18,
                    last_backup_recovery: {
                        duration_millis: 123, completed_at_unix_seconds: backupCompletedAt,
                        reached: "read_only_maintenance",
                    },
                    can_stop: !bootstrap,
                    desktop_notification_delivery: { state: "unavailable", occurred_at: backupCompletedAt },
                    observations: {
                        cordis: { active_fibers: 1, pending_fibers: 0, transitioning_fibers: 0, unavailable_fibers: 0 },
                        activity: { active_turns: 1, queued_turns: 2 },
                        event_delivery: {
                            sse: {
                                active_connections: 2, sampled_connections: 1,
                                pending_durable_events: 3, max_pending_durable_events: 3,
                            },
                            native_websocket: {
                                active_connections: 0, sampled_connections: 0,
                                pending_durable_events: 0, max_pending_durable_events: 0,
                            },
                            browser_websocket: {
                                active_connections: 1, sampled_connections: 1,
                                pending_durable_events: 0, max_pending_durable_events: 0,
                            },
                        },
                        sqlite: { allocated_bytes: 8192, reusable_bytes: 4096 },
                    },
                });
            } else if (pathname === "/api/v1/plugins") {
                assert.equal(request.method, "GET");
                reply(response, 200, { configured: true, verified: [
                    fixturePluginPackage("1.0.0", pluginOldDigest), fixturePluginPackage("2.0.0", pluginNewDigest),
                ], rejected: [{ directory_key: `plugin-${"3".repeat(64)}`, kind: "revoked", revocation: {
                    plugin_id: "fixture.worker", version: "3.0.0", package_sha256: "4".repeat(64),
                    revoked_at_unix_seconds: backupCompletedAt,
                } }] });
            } else if (maintenanceView && pathname === "/api/v1/notifications") {
                const isApproval = !readOnly && pendingApproval;
                reply(response, 200, { notifications: isApproval || readOnly ? [{
                    notification_id: "notice-1", event_id: "event-1", resource_version: 1,
                    state: "pending", occurred_at: "2026-11-23T00:00:00Z", severity: "warning",
                    session_id: isApproval ? session.session_id : null,
                    turn_id: isApproval ? pendingApproval.turn_id : null,
                    category: isApproval ? "approval" : "maintenance",
                    title: isApproval ? "等待审批" : "维护告警", suggested_action: "查看状态",
                }] : [], next_after: null });
            } else if (maintenanceView && pathname === "/api/v1/recovery") {
                recoveryReads++;
                reply(response, 403, { detail: "fixture-local-internal-path" });
            } else if (pathname === "/api/v1/plugins/fixture.worker/runtime") {
                reply(response, 200, { ...runtime, worker_health: runtime.active_version
                    ? { managed: true, connection: "ready", window: { state: "unhealthy", breaker: "open",
                        window_seconds: 300, samples: 2, error_rate_basis_points: 5000,
                        p95_latency_ms: 21, baseline_latency_ms: null },
                        resources: { cpu_millis: 0, resident_memory_bytes: 4_194_304, active_calls: 2 },
                        dependencies: { state: "degraded", bound_services: 1, missing_optional_services: 2,
                            future_diagnostic: "fixture-internal-dependency-detail" },
                        last_fault: { code: "transport_unavailable", origin: "host",
                            observed_at_unix_seconds: backupCompletedAt, future_observation: "fixture-internal-fault" } }
                    : { managed: true, connection: "not_selected" } });
            } else if (/^\/api\/v1\/plugins\/fixture\.worker\/(upgrade|rollback|disable)$/.test(pathname)) {
                assert.equal(request.method, "POST");
                assert.equal(request.headers.origin, `http://${request.headers.host}`);
                const action = pathname.split("/").at(-1);
                const body = await jsonInput(request);
                pluginChanges.push({ ...body, action });
                const binding = {
                    plugin_id: runtime.plugin_id, action, target_version: body.target_version,
                    package_sha256: body.package_sha256,
                };
                assert.equal(body.expected_revision, runtime.revision);
                if (!body.confirmation_token) {
                    reply(response, 202, {
                        ...binding, revision: runtime.revision, state: "confirmation_required",
                        confirmation_token: "e".repeat(64), expires_at_unix_seconds: 2_000_000_000,
                        requires_state_migration: action === "upgrade",
                    });
                    return;
                }
                assert.deepEqual(pluginChanges.at(-1), { ...pluginChanges.at(-2), confirmation_token: "e".repeat(64) });
                runtime = {
                    ...runtime,
                    revision: runtime.revision + 1,
                    previous_version: runtime.active_version, previous_package_sha256: runtime.active_package_sha256,
                    active_version: action === "disable" ? null : body.target_version,
                    active_package_sha256: action === "disable" ? null : body.package_sha256,
                };
                reply(response, 202, { ...runtime, ...binding, state: "applied" });
            } else if (pathname === "/api/v1/sessions/fixture-session/approval") {
                reply(response, 200, pendingApproval ?? null);
            } else if (pendingApproval && pathname === `/api/v1/approvals/${pendingApproval.approval_id}/respond`) {
                assert.equal(request.method, "POST");
                assert.equal(request.headers.origin, `http://${request.headers.host}`);
                const body = await jsonInput(request);
                assert.equal(body.approval_id, pendingApproval.approval_id);
                assert.equal(body.turn_state_version, pendingApproval.turn_state_version);
                assert.ok(body.request_id && body.idempotency_key);
                assert.deepEqual(Object.keys(body).sort(),
                    ["approval_id", "decision", "idempotency_key", "request_id", "turn_state_version"]);
                commands.push(body);
                const { approval_id, turn_id } = pendingApproval;
                pendingApproval = undefined;
                publish("ApprovalResolved", { approval_id, decision: body.decision }, turn_id);
                if (body.decision === "approved") {
                    publish("TurnApprovalResumed", { turn_id, state: "Running", state_version: 4 }, turn_id);
                    publish("TurnCompleted", { turn_id, state: "Completed", state_version: 5 }, turn_id);
                } else {
                    publish(body.decision === "denied" ? "TurnApprovalDenied" : "TurnApprovalCancelled",
                        { turn_id, state: "Cancelled", state_version: 4 }, turn_id);
                }
                reply(response, 202, { approval_id, state: "resolved" });
            } else if (pathname === "/api/v1/sessions" && request.method === "POST") {
                commands.push(await jsonInput(request));
                reply(response, 201, { session_id: "fixture-session" });
            } else if (pathname.endsWith("/snapshot")) {
                if (sessionRecovery && pathname === "/api/v1/sessions/isolated/snapshot") {
                    const isolation = quarantinedAttempts ? {
                        state: "RecoveryError", state_version: 1,
                        recovery: { state: "RecoveryError", issue_code: "event_sequence_gap",
                            revision: 2, sequence: 4, detail: "private-recovery-error" },
                    } : { state: "Active", state_version: 0 };
                    reply(response, 200, { session_id: "isolated", last_sequence: 0, ...isolation });
                    return;
                }
                const activeTurns = maintenanceView && pendingApproval ? [{
                    turn_id: pendingApproval.turn_id, state: "WaitingApproval",
                    state_version: pendingApproval.turn_state_version,
                }] : [];
                reply(response, 200, { ...session, last_sequence: 0, retention_until_unix_seconds: retentionEndsAt,
                    snapshot_json: JSON.stringify({ active_turns: activeTurns }) });
            } else if (pathname === "/api/v1/sessions/fixture-session/backup") {
                reply(response, 200, {
                    last_successful_full_backup_unix_seconds: backupCompletedAt,
                    recoverable_cursor: "fixture-session:0",
                    current_cursor: primaryStorageFault ? null : `fixture-session:${currentSequence}`,
                    possible_event_loss_window: !primaryStorageFault && currentSequence > 0
                        ? { earliest_unix_millis: uncoveredStart, latest_unix_millis: uncoveredEnd }
                        : null,
                });
            } else if (pathname.endsWith("/events/stream")) {
                if (sessionRecovery && pathname === "/api/v1/sessions/isolated/events/stream") {
                    quarantinedAttempts++;
                    reply(response, 409, { code: "session_recovery_required", detail: "private-recovery-error", retryable: false });
                    return;
                }
                response.writeHead(200, { "content-type": "text/event-stream" });
                response.write(": connected\n\n");
                streams.add(response);
                response.on("close", () => streams.delete(response));
            } else if (["/api/v1/sessions/fixture-session/archive", "/api/v1/sessions/fixture-session/restore"]
                .includes(pathname) && request.method === "POST") {
                const command = await jsonInput(request);
                commands.push(command);
                const archiving = pathname.endsWith("/archive");
                if (command.state_version !== session.state_version) {
                    reply(response, 409, { detail: "会话版本冲突" });
                    return;
                }
                session = { ...session, state: archiving ? "Archived" : "Active", state_version: session.state_version + 1 };
                if (conflict) {
                    conflict = false;
                    reply(response, 409, { detail: "会话已由另一个终端归档" });
                    return;
                }
                publish(archiving ? "SessionArchived" : "SessionRestored", session);
                reply(response, 200, session);
            } else if (pathname.endsWith("/turns") && request.method === "POST") {
                commands.push(await jsonInput(request));
                const turn = { turn_id: "fixture-turn", state: "Running", state_version: 2 };
                publish("TurnAccepted", turn, turn.turn_id);
                reply(response, 202, turn);
            } else if (pathname.endsWith("/cancel") && request.method === "POST") {
                commands.push(await jsonInput(request));
                reply(response, 202, { turn_id: "fixture-turn", state: "Cancelled", state_version: 3 });
            } else {
                reply(response, 404, { detail: "missing" });
            }
        } catch (error) {
            response.destroy(error);
        }
    }).listen(0, "127.0.0.1");
    await once(server, "listening");
    return { server, origin: `http://127.0.0.1:${server.address().port}`, commands, aborts, streams, exchanges,
        pluginChanges, bumpPluginRevision, offerApproval, enterMaintenance, reopenPrimary, publish,
        recoveryReads: () => recoveryReads,
        quarantinedAttempts: () => quarantinedAttempts };
}

async function stopProcess(child) {
    if (child.exitCode !== null || child.signalCode !== null) return;
    const exited = once(child, "exit").catch(() => {});
    child.kill();
    await Promise.race([exited, pause(2_000)]);
}

async function realRuntime(directory, t, { polling, withOutput, realApproval }) {
    const data = join(directory, "service-data");
    if (realApproval) await createPrivateFixtureDirectory(data);
    const args = ["--data-dir", data, "--bind", "127.0.0.1:0"];
    const env = { ...process.env, CODEAGENT_BEARER_TOKEN: token };
    delete env.CODEAGENT_OTLP_ENDPOINT;
    delete env.CODEAGENT_MODEL_TOKEN;
    delete env.CODEAGENT_CHECKPOINT_SEAL_KEY;
    if (realApproval) env.CODEAGENT_CHECKPOINT_SEAL_KEY = "42".repeat(32);
    if (polling || withOutput || realApproval) {
        const profile = join(directory, "test-profile.yaml");
        const input = polling ? "transport:\n  sse: false\n" : "";
        const snapshots = withOutput ? "storage:\n  snapshot_fact_threshold: 1\n" : "";
        const approval = realApproval ? "runtime:\n  artifact_tool_enabled: true\n" : "";
        await writeFile(profile, input + snapshots + approval, { flag: "wx" });
        args.push("--profile", profile);
    }
    if (withOutput || realApproval) {
        let modelCalls = 0;
        const model = createServer(async (request, response) => {
            if (request.url !== "/v1/chat/completions") return reply(response, 404, {});
            try {
                const input = await jsonInput(request);
                let choice = { finish_reason: "stop", message: { role: "assistant", content: replyText } };
                if (realApproval && modelCalls++ === 0) {
                    assert.ok(input.tools.some(tool => tool.function.name === "save_artifact"));
                    choice = {
                        finish_reason: "tool_calls",
                        message: {
                            role: "assistant", content: null,
                            tool_calls: [{ id: "save-fixture-note", type: "function", function: {
                                name: "save_artifact", arguments: JSON.stringify({ text: noteText }),
                            } }],
                        },
                    };
                } else if (realApproval) {
                    assert.equal(input.messages.at(-1).role, "tool");
                    choice.message.content = noteReceipt;
                }
                reply(response, 200, { choices: [choice],
                    usage: { prompt_tokens: 2, completion_tokens: 3, total_tokens: 5 } });
            } catch (error) {
                response.destroy(error);
            }
        }).listen(0, "127.0.0.1");
        await once(model, "listening");
        t.after(() => {
            model.close();
            model.closeAllConnections();
        });
        args.push("--model-address", `127.0.0.1:${model.address().port}`, "--model", "test");
    }
    const child = spawn(serverBinary, args, {
        stdio: ["ignore", "pipe", "pipe"], windowsHide: true,
        env,
    });
    t.after(() => stopProcess(child));
    let output = "";
    child.stdout.on("data", chunk => { output += chunk; });
    child.stderr.on("data", chunk => { output += chunk; });
    let failure;
    child.on("error", error => { failure = error; });
    let origin;
    try {
        origin = await waitFor("启动实际服务端", () => {
            if (failure) throw failure;
            if (child.exitCode !== null) throw new Error(output);
            return /CodeAgent listening on (http:\/\/127\.0\.0\.1:\d+)/.exec(output)?.[1];
        });
    } catch (error) {
        await stopProcess(child);
        throw error;
    }
    return { origin, child };
}

async function waitFor(stage, condition) {
    for (let attempt = 0; attempt < 100; attempt++) {
        const result = await condition();
        if (result) return result;
        await pause(50);
    }
    throw new Error(`浏览器未在预期时间内完成：${stage}`);
}

async function connectDevTools(browserProcess) {
    let stderr = "";
    const webSocketUrl = await new Promise((resolve, reject) => {
        const deadline = setTimeout(() => reject(new Error(`Chromium 调试端口未就绪。\n${stderr}`)), 5_000);
        deadline.unref();
        browserProcess.stderr.on("data", chunk => {
            stderr += chunk;
            const match = /DevTools listening on (ws:\/\/[^\s]+)/.exec(stderr);
            if (match) {
                clearTimeout(deadline);
                resolve(match[1]);
            }
        });
        browserProcess.once("error", reject);
        browserProcess.once("exit", () => reject(new Error(stderr)));
    });
    const endpoint = new URL(webSocketUrl);
    const targets = await (await fetch(`http://${endpoint.host}/json/list`, {
        signal: AbortSignal.timeout(4_000),
    })).json();
    const socket = new WebSocket(targets.find(target => target.type === "page").webSocketDebuggerUrl);
    await once(socket, "open", { signal: AbortSignal.timeout(4_000) });
    let nextId = 0;
    const waiting = new Map();
    socket.addEventListener("message", ({ data }) => {
        const result = JSON.parse(data);
        const callback = waiting.get(result.id);
        waiting.delete(result.id);
        callback?.(result);
    });
    function send(method, params = {}) {
        const id = ++nextId;
        return new Promise((resolve, reject) => {
            const deadline = setTimeout(() => {
                waiting.delete(id);
                reject(new Error(`Chromium 调试命令超时：${method}`));
            }, 4_000);
            waiting.set(id, packet => {
                clearTimeout(deadline);
                if (packet.error) reject(new Error(packet.error.message));
                else resolve(packet.result);
            });
            socket.send(JSON.stringify({ id, method, params }));
        });
    }
    return {
        socket, send,
        requestClose() {
            socket.send(JSON.stringify({ id: ++nextId, method: "Browser.close" }));
        },
        async evaluate(expression) {
            const response = await send("Runtime.evaluate", { expression, returnByValue: true, awaitPromise: true });
            if (response.exceptionDetails) throw new Error(response.exceptionDetails.exception?.description ?? "页面脚本异常");
            return response.result.value;
        },
    };
}

async function removeBrowserProfile(profile, temporaryRoot) {
    const resolved = await realpath(profile);
    if (dirname(resolved) !== temporaryRoot) throw new Error("测试目录不在预期临时目录内。");
    await rm(resolved, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
}

async function exerciseWorkspace(t, { polling = false, withOutput = false, bootstrap = false, deleting = false,
    stopping = false, exporting = false, managingPlugins = false, approving = false, realApproval = false,
    diagnosticExport = false, manualBackup = false, manualHealth = false, credentialLogout = false,
    maintenanceView = false, sessionRecovery = false, backupFault = false, modelHealthFixture = false,
    promptAbort = false } = {}) {
    const temporaryRoot = await realpath(tmpdir());
    const profile = await mkdtemp(join(temporaryRoot, "codeagent-web-"));
    let runtime;
    try {
        runtime = serverBinary && !bootstrap && !maintenanceView && !sessionRecovery && !backupFault && !modelHealthFixture && !promptAbort
            ? await realRuntime(profile, t, { polling, withOutput, realApproval })
            : await mockRuntime(bootstrap, { maintenanceView, sessionRecovery, modelHealthFixture, promptAbort });
    } catch (error) {
        await removeBrowserProfile(profile, temporaryRoot);
        throw error;
    }
    const { server, commands, streams, origin, exchanges, child, pluginChanges, bumpPluginRevision, offerApproval } = runtime;
    if (maintenanceView) offerApproval();
    if (server) {
        t.after(() => {
            server.close();
            server.closeAllConnections();
        });
    }
    const chrome = spawn(browser, [
        "--headless", "--disable-gpu", "--no-first-run", "--no-default-browser-check",
        "--disable-background-networking", "--no-proxy-server",
        "--remote-debugging-port=0", `--user-data-dir=${profile}`, "about:blank",
    ], { stdio: ["ignore", "ignore", "pipe"], windowsHide: true });
    let devtools;
    t.after(async () => {
        // 先让 Chromium 关闭子进程，避免 Windows 在删除临时目录时仍持有词典文件。
        if (devtools?.socket.readyState === WebSocket.OPEN && chrome.exitCode === null) {
            const exited = once(chrome, "exit").catch(() => {});
            devtools.requestClose();
            await Promise.race([exited, pause(2_000)]);
        }
        await stopProcess(chrome);
        devtools?.socket.close();
        await removeBrowserProfile(profile, temporaryRoot);
    });
    devtools = await connectDevTools(chrome);
    await devtools.send("Page.navigate", { url: `${origin}/ui` });
    await waitFor("加载页面", () => devtools.evaluate("document.readyState === 'complete' && Boolean(document.querySelector('#token'))"));
    if (backupFault) await interceptBackupRequest(devtools);
    const issued = realApproval || diagnosticExport || credentialLogout ? await issueBrowserCredentials(origin) : undefined;
    if (bootstrap || issued) {
        await devtools.evaluate(`
            document.querySelector('#device-id').value = ${JSON.stringify(issued?.device_id ?? "fixture-device")};
            document.querySelector('#nonce').value = ${JSON.stringify(issued?.nonce ?? browserNonce)};
            document.querySelector('#bootstrap').requestSubmit();
        `);
    } else {
        await devtools.evaluate(`document.querySelector('#token').value = ${JSON.stringify(token)}; document.querySelector('#connect').requestSubmit()`);
    }
    await waitFor("连接服务", () => devtools.evaluate(`(() => {
        const notice = document.querySelector('#notice');
        if (!notice.hidden) throw new Error(notice.textContent);
        return !document.querySelector('#workspace').hidden;
    })()`));
    if (bootstrap || issued) assert.equal(await devtools.evaluate("document.querySelector('#stop-service').hidden"), true);
    if (maintenanceView) {
        await exerciseMaintenanceView(devtools, runtime);
        return;
    }
    if (sessionRecovery) {
        await exerciseSessionRecovery(devtools, runtime);
        return;
    }
    if (credentialLogout) {
        await waitFor("浏览器短期凭据可注销", () => devtools.evaluate("!document.querySelector('#logout').hidden"));
        await devtools.evaluate("document.querySelector('#logout').click()");
        await waitFor("当前短期凭据注销", () => devtools.evaluate(
            "document.querySelector('#server-state').textContent === '凭据已注销' && document.querySelector('#workspace').hidden",
        ));
        assert.equal(await devtools.evaluate("localStorage.length + sessionStorage.length"), 0);
        return;
    }
    if (diagnosticExport) {
        await exerciseDiagnosticExport(devtools, profile);
        return;
    }
    if (issued) {
        await exerciseRealApproval(devtools, origin, issued, profile);
        return;
    }
    if (managingPlugins) {
        await exercisePluginManagement(devtools, pluginChanges, bumpPluginRevision);
        return;
    }
    if (approving) {
        await exerciseApprovalPanel(devtools, commands, streams, offerApproval);
        return;
    }
    if (manualBackup) {
        await exerciseManualBackup(devtools, origin, profile);
        return;
    }
    if (manualHealth || modelHealthFixture) {
        await waitFor("健康检查已可用", () => devtools.evaluate(
            "Boolean(document.querySelector('#manual-health-check:not([hidden]):not([disabled])'))",
        ));
        await devtools.evaluate("document.querySelector('#manual-health-check').click()");
        await waitFor("收到本机健康报告", () => devtools.evaluate(
            "document.querySelector('#manual-health-result:not([hidden])')?.textContent.includes('SQLite 正常')",
        ));
        const summary = await devtools.evaluate("document.querySelector('#manual-health-result').textContent");
        assert.match(summary, /进程 正常.*Cordis 正常/);
        if (modelHealthFixture) {
            assert.match(summary, /模型依赖 超时/);
            assert.doesNotMatch(summary, /外部依赖 未检查/);
        } else {
            assert.match(summary, /外部依赖 未检查/);
            assert.doesNotMatch(summary, /模型依赖/);
        }
        assert.equal(await devtools.evaluate("document.querySelector('#manual-health-plugins').hidden"), true);
        return;
    }
    if (stopping) {
        assert.equal(await devtools.evaluate("document.querySelector('#stop-service').hidden"), false);
        await devtools.evaluate("document.querySelector('#stop-service').click()");
        assert.equal(await devtools.evaluate("document.querySelector('#stop-dialog').open"), true);
        await devtools.evaluate("document.querySelector('#stop-cancel').click()");
        assert.equal(await devtools.evaluate("document.querySelector('#stop-dialog').open"), false);
        assert.equal(child.exitCode, null);
        await devtools.evaluate("document.querySelector('#stop-service').click(); document.querySelector('#stop-confirm').click()");
        await waitFor("收到停机回执", () => devtools.evaluate("document.querySelector('#server-state').textContent === '已请求停止'"));
        await waitFor("实际服务完成排空", () => child.exitCode === 0);
        const status = JSON.parse(await readFile(join(profile, "service-data", "service-status.json"), "utf8"));
        assert.equal(status.state, "Stopped");
        return;
    }
    if (commands) {
        await waitFor("会话目录显示保留截止时间", () => devtools.evaluate(
            "document.querySelector('#catalog-entries time')?.dateTime",
        ));
        assert.deepEqual(await devtools.evaluate(`Array.from(document.querySelectorAll('#catalog-entries li'), row =>
            [row.querySelector('button').title, row.querySelector('time')?.dateTime ?? null])`), [
            ["fixture-session", new Date(retentionEndsAt * 1_000).toISOString()], ["old-session", null],
        ]);
        assert.match(await devtools.evaluate("document.querySelector('#cordis-summary:not([hidden])')?.textContent"), /Cordis Fiber 活动 1/);
        assert.match(await devtools.evaluate("document.querySelector('#activity-summary:not([hidden])')?.textContent"), /等待队列 2/);
        const delivery = await devtools.evaluate("document.querySelector('#event-delivery-summary:not([hidden])')?.textContent");
        assert.match(delivery, /服务端待投递事件.*SSE 3 条.*已观测 1\/2 条连接.*浏览器 WebSocket 0 条/);
        assert.match(await devtools.evaluate("document.querySelector('#sqlite-summary:not([hidden])')?.textContent"), /SQLite 逻辑页已用/);
        assert.equal(await devtools.evaluate(
            "document.querySelector('#backup-summary time')?.dateTime",
        ), new Date(backupCompletedAt * 1_000).toISOString());
        assert.match(await devtools.evaluate("document.querySelector('#backup-retention:not([hidden])')?.textContent"), /18 天/);
        assert.match(await devtools.evaluate("document.querySelector('#backup-recovery:not([hidden])')?.textContent"), /123 毫秒.*只读维护/);
        assert.equal(await devtools.evaluate(
            "document.querySelector('#desktop-delivery:not([hidden])')?.textContent",
        ), "系统桌面不可用，请查看通知收件箱");
    }
    assert.equal(await devtools.evaluate("document.querySelector('#session-lifecycle')?.disabled"), true);
    await devtools.evaluate("document.querySelector('#session-title').value = '样例会话'; document.querySelector('#create-session').requestSubmit()");
    const subscribed = polling ? "正在轮询" : "已订阅";
    await waitFor("订阅会话事件", () => devtools.evaluate(`document.querySelector('#subscription').textContent === ${JSON.stringify(subscribed)}`));
    if (promptAbort) {
        await exercisePromptAbort(devtools, runtime);
        return;
    }
    if (backupFault) {
        await exerciseBackupFault(devtools, runtime);
        return;
    }
    if (commands) assert.equal(await devtools.evaluate("document.querySelector('#session-retention time')?.dateTime"),
        new Date(retentionEndsAt * 1_000).toISOString());
    if (exporting) {
        // 将真实下载限制在本次浏览器测试目录。
        const downloadPath = join(profile, "downloads");
        await devtools.send("Browser.setDownloadBehavior", { behavior: "allow", downloadPath });
        const file = join(downloadPath, "codeagent-session.zip");
        const downloaded = () => readFile(file).catch(error => {
            if (error.code !== "ENOENT") throw error;
        });
        await devtools.evaluate("document.querySelector('#session-export').click()");
        await waitFor("显示会话导出确认", () => devtools.evaluate("document.querySelector('#export-dialog').open"));
        assert.equal(await downloaded(), undefined);
        await devtools.evaluate("document.querySelector('#session-export-confirm').click()");
        await waitFor("浏览器收到会话 ZIP", downloaded);
        assert.deepEqual([...((await downloaded()).subarray(0, 4))], [80, 75, 3, 4]);
        return;
    }
    if (deleting) {
        const sessionId = await devtools.evaluate("document.querySelector('#active-id').textContent");
        const snapshot = `/api/v1/sessions/${encodeURIComponent(sessionId)}/snapshot`;
        const snapshotStatus = () => devtools.evaluate(
            `fetch(${JSON.stringify(snapshot)}, {headers: {Authorization: ${JSON.stringify("Bearer " + token)}}}).then(r => r.status)`,
        );
        await waitFor("启用删除预览", () => devtools.evaluate("!document.querySelector('#session-delete').disabled"));
        await devtools.evaluate("document.querySelector('#session-delete').click()");
        await waitFor("显示独立确认动作", () => devtools.evaluate("!document.querySelector('#session-delete-confirmation').hidden"));
        assert.equal(await snapshotStatus(), 200);
        await devtools.evaluate("document.querySelector('#session-delete-confirm').click()");
        await waitFor("收到删除回执", () => devtools.evaluate("document.querySelector('#empty-session').textContent === '会话已删除。'"));
        assert.equal(await snapshotStatus(), 404);
        assert.equal(await devtools.evaluate("localStorage.length + sessionStorage.length"), 0);
        return;
    }
    if (commands) await waitFor("显示已覆盖的可恢复位置", () => devtools.evaluate(
        "document.querySelector('#session-backup')?.textContent.includes('可恢复事件序号 0')"
        + " && document.querySelector('#session-backup')?.textContent.includes('已覆盖当前事件')",
    ));
    if (commands) {
        await devtools.evaluate("document.querySelector('#session-lifecycle').click()");
        await waitFor("显示服务端归档状态", () => devtools.evaluate(
            "document.querySelector('#session-state').textContent === '已归档'"
            + " && document.querySelector('#turn-controls').disabled"
            + " && !document.querySelector('#session-lifecycle').disabled",
        ));
        if (bootstrap) {
            assert.equal(await devtools.evaluate(
                "document.querySelector('#notice').textContent.includes('会话状态已变化')",
            ), true);
        }
        await devtools.evaluate("document.querySelector('#session-lifecycle').click()");
        await waitFor("恢复会话后允许提交", () => devtools.evaluate(
            "document.querySelector('#session-state').textContent === '活动'"
            + " && !document.querySelector('#turn-controls').disabled",
        ));
    }
    await devtools.evaluate("document.querySelector('#turn-input').value = '整理变更'; document.querySelector('#submit-turn').requestSubmit()");
    await waitFor("接收 Turn 事件", () => devtools.evaluate("document.querySelector('#events').textContent.includes('TurnAccepted')"));
    if (commands) {
        assert.equal(await devtools.evaluate("document.querySelector('#session-lifecycle').disabled"), true);
        assert.equal(await devtools.evaluate(
            "document.querySelector('#session-backup').textContent.includes('已覆盖当前事件')",
        ), false);
        await waitFor("订阅到新事件后自动刷新主库位置", () => devtools.evaluate(
            `document.querySelector('#session-backup')?.textContent.includes('主库事件序号 ${bootstrap ? 2 : 3}')`,
        ));
        assert.deepEqual(await devtools.evaluate(
            "Array.from(document.querySelectorAll('#session-backup time'), time => time.dateTime)",
        ), [new Date(uncoveredStart).toISOString(), new Date(uncoveredEnd).toISOString()]);
    }
    if (withOutput) {
        const output = "document.querySelector('#outputs .output-text')";
        const text = JSON.stringify(replyText);
        await waitFor("展示持久回复", () => devtools.evaluate(`${output}?.textContent === ${text}`));
        assert.equal(await devtools.evaluate(`${output}.childElementCount`), 0);
        await devtools.evaluate("document.querySelector('#open-session').requestSubmit()");
        await waitFor("从快照重读正文", () => devtools.evaluate(`${output}?.textContent === ${text}`));
    } else {
        await devtools.evaluate("document.querySelector('#turns button').click()");
        await waitFor("取消 Turn", () => devtools.evaluate("document.querySelector('#turns').textContent.includes('已取消')"));
    }
    if (commands) {
        assert.equal(commands.length, 5);
        assert.equal(commands[1].state_version, 0);
        assert.equal(commands[2].state_version, 1);
        assert.equal(commands[4].state_version, 2);
        for (const command of commands) {
            assert.ok(command.request_id);
            assert.ok(command.idempotency_key);
        }
    }
    assert.equal(await devtools.evaluate("localStorage.length + sessionStorage.length"), 0);
    assert.equal(await devtools.evaluate("document.querySelector('#token').value"), "");
    if (bootstrap) {
        assert.deepEqual(exchanges, [{
            method: "POST", origin, search: "", body: { device_id: "fixture-device", nonce: browserNonce },
        }]);
        assert.equal(await devtools.evaluate("document.querySelector('#nonce').value"), "");
        assert.equal(await devtools.evaluate("location.search + location.hash"), "");
    }
    await devtools.send("Emulation.setDeviceMetricsOverride", { width: 390, height: 844, deviceScaleFactor: 1, mobile: true });
    assert.equal(await devtools.evaluate("document.documentElement.scrollWidth <= window.innerWidth"), true);
    await devtools.evaluate("document.querySelector('#disconnect').click()");
    if (streams) await waitFor("释放 SSE 连接", () => streams.size === 0);
    assert.equal(await devtools.evaluate("document.querySelector('#workspace').hidden"), true);
}

async function exercisePromptAbort(devtools, runtime) {
    await waitFor("输入区可提交", () => devtools.evaluate("!document.querySelector('#turn-controls').disabled"));
    await devtools.evaluate(
        "document.querySelector('#turn-input').value = '整理变更'; document.querySelector('#submit-turn').requestSubmit()");
    await waitFor("显示已提交", () => devtools.evaluate(
        "document.querySelector('#turns').textContent.includes('已提交')",
    ));
    await waitFor("停止按钮可用", () => devtools.evaluate(
        "!document.querySelector('#abort-run').hidden && !document.querySelector('#abort-run').disabled",
    ));
    await devtools.evaluate("document.querySelector('#abort-run').click()");
    await waitFor("显示停止提示", () => devtools.evaluate(
        "document.querySelector('#notice').textContent.includes('已请求停止当前运行')",
    ));
    assert.equal(runtime.aborts.length, 1);
    assert.deepEqual(runtime.aborts[0], {});
    assert.equal(await devtools.evaluate("document.querySelector('#abort-run').disabled"), true);
}

async function exerciseDiagnosticExport(devtools, profile) {
    // 下载路径由浏览器设置，只向该用例的临时目录写入 ZIP。
    const downloadPath = join(profile, "diagnostics-downloads");
    const file = join(downloadPath, "codeagent-diagnostics.zip");
    await devtools.send("Browser.setDownloadBehavior", { behavior: "allow", downloadPath });
    const saved = () => readFile(file).catch(error => {
        if (error.code !== "ENOENT") throw error;
    });
    await devtools.evaluate("document.querySelector('#diagnostics-export').click()");
    await waitFor("生成准备完成", () => devtools.evaluate(
        "document.querySelector('#diagnostics-dialog').open && !document.querySelector('#diagnostics-confirm').disabled"
        + " && document.querySelector('#diagnostics-confirm').textContent === '确认生成'",
    ));
    assert.equal(await devtools.evaluate("document.querySelector('#diagnostics-save').hidden"), true);
    assert.equal(await saved(), undefined);
    await devtools.evaluate("document.querySelector('#diagnostics-confirm').click()");
    await waitFor("下载内容通过浏览器完整性核验", () => devtools.evaluate(
        "!document.querySelector('#diagnostics-save').hidden",
    ));
    assert.equal(await saved(), undefined);
    await devtools.evaluate("document.querySelector('#diagnostics-save').click()");
    const archive = await waitFor("保存已校验的诊断包", saved);
    assert.deepEqual([...archive.subarray(0, 4)], [80, 75, 3, 4]);
    assert.ok(archive.includes("diagnostics.json") && archive.includes("manifest.json"));
}

async function exercisePluginManagement(devtools, changes, bumpRevision) {
    await devtools.evaluate("document.querySelector('#manage-plugins').click()");
    assert.equal(await devtools.evaluate("document.querySelector('#plugin-dialog').open"), true);
    const lookup = id => devtools.evaluate(`
        document.querySelector('#plugin-id').value = ${JSON.stringify(id)};
        document.querySelector('#plugin-lookup').requestSubmit();
    `);
    await lookup("fixture.unmanaged");
    await waitFor("不可管理插件提示", () => devtools.evaluate("!document.querySelector('#plugin-notice').hidden"));
    assert.equal(await devtools.evaluate("document.querySelector('#plugin-runtime').hidden"), true);
    const inventoryRow = version => `Array.from(document.querySelectorAll('#plugin-inventory-entries li'))
        .find(row => row.querySelector('strong').textContent.endsWith(${JSON.stringify(` · ${version}`)}))`;
    await waitFor("读取已验签和撤销版本", () => devtools.evaluate(
        `(${inventoryRow("3.0.0")})?.textContent.includes('已撤销') && Boolean(${inventoryRow("2.0.0")})`,
    ));
    await devtools.evaluate(`(${inventoryRow("2.0.0")}).querySelector('button').click()`);
    const revision = expected => waitFor(`显示修订 ${expected}`, () => devtools.evaluate(
        `document.querySelector('#plugin-runtime-revision').textContent === '${expected}' && !document.querySelector('#plugin-runtime').hidden`,
    ));
    await revision(7);
    assert.equal(await devtools.evaluate("document.querySelector('#plugin-worker-health').hidden"), false);
    assert.match(await devtools.evaluate("document.querySelector('#plugin-worker-breaker').textContent"), /已熔断/);
    assert.match(await devtools.evaluate("document.querySelector('#plugin-worker-window').textContent"), /300 秒.*50\.00%/);
    assert.deepEqual(await devtools.evaluate(
        "['cpu', 'rss', 'disk', 'active-calls'].map(key => document.querySelector('#plugin-worker-' + key).textContent)",
    ), ["0 ms", "4,194,304 字节", "未知", "2"]);
    assert.equal(await devtools.evaluate(`document.querySelector('#plugin-worker-failure').textContent ===
        ('宿主观测 · 传输不可用 · ' + new Date(${backupCompletedAt * 1_000})
            .toLocaleString('zh-CN', { dateStyle: 'short', timeStyle: 'medium' }))`), true);
    assert.equal(await devtools.evaluate("document.querySelector('#plugin-worker-dependencies').textContent"),
        "装配降级 · 已绑定服务 1 项 · 缺失可选依赖 2 项 · 外部依赖未检查");
    assert.equal(await devtools.evaluate("document.querySelector('#plugin-target-version').value"), "2.0.0");
    assert.equal(await devtools.evaluate("document.querySelector('#plugin-target-digest').value"), pluginNewDigest);
    const upgrade = () => devtools.evaluate("document.querySelector('#plugin-upgrade-form').requestSubmit()");
    const preview = () => waitFor("显示确认页", () => devtools.evaluate("!document.querySelector('#plugin-preview').hidden"));
    const click = id => devtools.evaluate(`document.querySelector('#${id}').click()`);
    bumpRevision();
    await upgrade();
    await revision(8);
    assert.equal(changes.length, 0);
    await upgrade();
    await preview();
    assert.equal(await devtools.evaluate("document.querySelector('#plugin-preview-migration').hidden"), false);
    assert.equal(changes.length, 1);
    assert.equal(changes[0].confirmation_token, undefined);
    await click("plugin-preview-cancel");
    assert.equal(changes.length, 1);
    await upgrade();
    await preview();
    await click("plugin-confirm");
    await revision(9);
    await waitFor("升级后清单显示新活动版本", () => devtools.evaluate(
        `(${inventoryRow("2.0.0")})?.textContent.includes('活动版本')`,
    ));
    await click("plugin-rollback");
    await preview();
    assert.equal(await devtools.evaluate("document.querySelector('#plugin-preview-migration').hidden"), true);
    await click("plugin-confirm");
    await revision(10);
    await click("plugin-disable");
    await preview();
    await click("plugin-confirm");
    await revision(11);
    assert.equal(await devtools.evaluate("document.querySelector('#plugin-runtime-active').textContent"), "无");
    assert.deepEqual(changes.filter(change => change.confirmation_token).map(change => [
        change.action, change.expected_revision, change.target_version, change.package_sha256,
    ]), [
        ["upgrade", 8, "2.0.0", pluginNewDigest],
        ["rollback", 9, "1.0.0", pluginOldDigest],
        ["disable", 10, "1.0.0", pluginOldDigest],
    ]);
}

async function exerciseManualBackup(devtools, origin, profile) {
    const directory = join(profile, "service-data", "backups");
    const manualImages = async () => (await readdir(directory)).filter(file => /^manual-[0-9a-f]{64}$/.test(file));
    await waitFor("启动全量备份验证完成", async () => {
        const response = await fetch(`${origin}/api/v1/status`, { headers: { Authorization: `Bearer ${token}` } });
        const status = await response.json();
        return status.can_create_backup && Number.isSafeInteger(status.last_successful_full_backup_unix_seconds);
    });
    await waitFor("显示备份操作", () => devtools.evaluate("!document.querySelector('#manual-backup').hidden"));
    await devtools.evaluate("document.querySelector('#manual-backup').click()");
    await waitFor("备份确认已准备", () => devtools.evaluate(
        "document.querySelector('#backup-dialog').open && document.querySelector('#backup-confirm').textContent === '确认备份' && !document.querySelector('#backup-confirm').disabled"));
    assert.deepEqual(await manualImages(), []);
    await devtools.evaluate("document.querySelector('#backup-confirm').click()");
    await waitFor("收到真实服务备份回执", () => devtools.evaluate(`(() => {
        const confirm = document.querySelector('#backup-confirm');
        if (!confirm.disabled && confirm.textContent === '重试同一备份') confirm.click();
        return document.querySelector('#backup-result').textContent.includes('备份已验证');
    })()`));
    const entries = await manualImages();
    assert.equal(entries.length, 1);
    const manifest = JSON.parse(await readFile(join(directory, entries[0], "manifest.json"), "utf8"));
    const image = await readFile(join(directory, entries[0], "database.sqlite"));
    assert.equal(manifest.sha256, createHash("sha256").update(image).digest("hex"));
    const rendered = await devtools.evaluate("document.querySelector('#backup-result').textContent");
    assert.ok(rendered.includes(entries[0]) && rendered.includes(manifest.sha256));
    assert.ok(!rendered.includes(profile));
}

async function exerciseApprovalPanel(devtools, commands, streams, offerApproval) {
    await devtools.evaluate(`
        document.querySelector('#session-id').value = 'fixture-session';
        document.querySelector('#open-session').requestSubmit();
    `);
    await waitFor("会话事件订阅", () => streams.size === 1);
    for (const [button, decision] of [["approval-allow", "approved"], ["approval-deny", "denied"], ["approval-cancel", "cancelled"]]) {
        offerApproval();
        await waitFor("读取审批摘要", () => devtools.evaluate(
            "!document.querySelector('#approval-card').hidden && !document.querySelector('#approval-actions').hidden",
        ));
        assert.equal(await devtools.evaluate("document.querySelector('#approval-risk').textContent"), "高");
        assert.equal(await devtools.evaluate("document.body.textContent.includes('mock-private-approval-text')"), false);
        await devtools.evaluate(`document.querySelector('#${button}').click()`);
        await waitFor("提交审批决定", () => commands.at(-1)?.decision === decision);
        await waitFor("审批状态更新", () => devtools.evaluate("document.querySelector('#approval-card').hidden"));
    }
    assert.deepEqual(commands.map(({ decision }) => decision), ["approved", "denied", "cancelled"]);
}

async function issueBrowserCredentials(origin) {
    const response = await fetch(`${origin}/api/v1/auth/browser/issue`, {
        method: "POST",
        headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json" },
        body: "{}",
    });
    assert.equal(response.status, 201);
    const issued = await response.json();
    assert.equal(issued.origin, origin);
    assert.ok(issued.device_id);
    assert.match(issued.nonce, /^[0-9a-f]{64}$/);
    assert.ok(issued.expires_at > Date.now() / 1000);
    return issued;
}

async function exerciseRealApproval(devtools, origin, issued, directory) {
    assert.equal(await devtools.evaluate("location.href"), `${origin}/ui`);
    const replay = await fetch(`${origin}/api/v1/auth/browser/redeem`, {
        method: "POST",
        headers: { Origin: origin, "Content-Type": "application/json" },
        body: JSON.stringify({ device_id: issued.device_id, nonce: issued.nonce }),
    });
    assert.equal(replay.status, 401);
    const capabilities = await (await fetch(`${origin}/api/v1/capabilities`, {
        headers: { Authorization: `Bearer ${token}` },
    })).json();
    assert.ok(capabilities.transports.includes("sse"));
    assert.ok(capabilities.features.includes("browser_websocket_events"));
    const traffic = await observeBrowserEventTraffic(devtools);
    await devtools.evaluate(`
        document.querySelector('#session-title').value = '浏览器签发与审批';
        document.querySelector('#create-session').requestSubmit();
    `);
    await waitFor("已兑换的设备创建会话", () => devtools.evaluate(
        "!document.querySelector('#session').hidden && !document.querySelector('#turn-controls').disabled",
    ));
    await waitFor("优先建立浏览器 WebSocket 事件订阅", () => devtools.evaluate(
        "document.querySelector('#subscription').dataset.transport === 'websocket'",
    ));
    const firstSocket = await waitFor("浏览器握手由服务端选择 codeagent.v1", () =>
        [...traffic.sockets.values()].find(entry => entry.status === 101 && entry.chosenProtocol === "codeagent.v1"));
    assert.equal(firstSocket.offeredTicket, true);
    assert.equal(firstSocket.credentialInAddress, false);
    assert.equal(firstSocket.sentAuthorization, false);
    await devtools.evaluate(`
        document.querySelector('#turn-input').value = '保存测试产物';
        document.querySelector('#submit-turn').requestSubmit();
    `);
    await waitFor("真实运行时等待审批", () => devtools.evaluate(
        "!document.querySelector('#approval-actions').hidden && !document.querySelector('#approval-allow').disabled",
    ));
    assert.match(await devtools.evaluate("document.querySelector('#approval-operation').textContent"), /artifact/);
    assert.equal(await devtools.evaluate(
        `document.body.textContent.includes(${JSON.stringify(noteText)})`,
    ), false);
    const artifacts = join(directory, "service-data", "artifacts");
    assert.deepEqual(await readdir(artifacts), []);
    await devtools.evaluate("document.querySelector('#approval-allow').click()");
    await waitFor("批准后真实 Turn 续跑并返回正文", () => devtools.evaluate(
        `document.querySelector('#outputs').textContent.includes(${JSON.stringify(noteReceipt)})`,
    ));
    assert.equal(await devtools.evaluate("document.querySelector('#approval-actions').hidden"), true);
    const published = await readdir(artifacts);
    assert.equal(published.length, 1);
    assert.equal(await readFile(join(artifacts, published[0]), "utf8"), noteText);
    await exerciseRealArtifact(devtools, directory, published[0]);
    await waitFor("切换会话关闭原 WebSocket", () => firstSocket.closed);
    assert.ok(firstSocket.durableReceived > 0);
    assert.equal(firstSocket.clientDataFrames, 0);
    assert.equal(traffic.sseRequests, 0);
}

async function observeBrowserEventTraffic(devtools) {
    const traffic = { sockets: new Map(), sseRequests: 0 };
    const header = (headers, key) => Object.entries(headers ?? {})
        .find(([name]) => name.toLowerCase() === key)?.[1];
    devtools.socket.addEventListener("message", ({ data }) => {
        const { method, params } = JSON.parse(data);
        if (method === "Network.webSocketCreated") {
            const address = new URL(params.url);
            if (!address.pathname.endsWith("/events/browser-ws")) return;
            traffic.sockets.set(params.requestId, {
                credentialInAddress: address.username !== "" || address.password !== ""
                    || [...address.searchParams.keys()].some(key => key !== "cursor"),
                durableReceived: 0, clientDataFrames: 0,
            });
        } else if (method === "Network.requestWillBeSent" && new URL(params.request.url).pathname.endsWith("/events/stream")) {
            traffic.sseRequests++;
        }
        const entry = traffic.sockets.get(params?.requestId);
        if (!entry) return;
        if (method === "Network.webSocketWillSendHandshakeRequest") {
            const offered = header(params.request.headers, "sec-websocket-protocol");
            // 只保留断言结果，票据及握手头不会进入测试日志。
            entry.offeredTicket = /^codeagent\.v1,\s*ticket\.[0-9a-f]{64}$/.test(offered ?? "");
            entry.sentAuthorization = header(params.request.headers, "authorization") !== undefined;
        } else if (method === "Network.webSocketHandshakeResponseReceived") {
            entry.status = params.response.status;
            entry.chosenProtocol = header(params.response.headers, "sec-websocket-protocol");
        } else if (method === "Network.webSocketFrameReceived" && params.response.opcode === 1) {
            try {
                const event = JSON.parse(params.response.payloadData);
                if (event.durability === "durable") entry.durableReceived++;
            } catch { /* 分片未组装前无法识别持久事件。 */ }
        } else if (method === "Network.webSocketFrameSent" && [1, 2].includes(params.response.opcode)) {
            entry.clientDataFrames++;
        } else if (method === "Network.webSocketClosed") {
            entry.closed = true;
        }
    });
    await devtools.send("Network.enable");
    return traffic;
}

async function exerciseRealArtifact(devtools, directory, filename) {
    await devtools.evaluate("document.querySelector('#artifact-refresh').click()");
    await waitFor("刷新后显示已托管产物", () => devtools.evaluate(
        `document.querySelector('#artifact-list').textContent.includes(${JSON.stringify(filename)})`,
    ));
    await devtools.evaluate("document.querySelector('#artifact-list button').click()");
    await waitFor("浏览器以纯文本预览工具产物", () => devtools.evaluate(
        `document.querySelector('#artifact-preview-text').textContent === ${JSON.stringify(noteText)}`,
    ));
    assert.equal(await devtools.evaluate("document.querySelector('#artifact-preview-text').childElementCount"), 0);
    assert.equal(await devtools.evaluate("document.querySelector('#artifact-preview-digest').textContent"),
        createHash("sha256").update(noteText).digest("hex"));
    const downloadPath = join(directory, "artifact-downloads");
    await devtools.send("Browser.setDownloadBehavior", { behavior: "allow", downloadPath });
    const downloaded = () => readFile(join(downloadPath, filename), "utf8").catch(error => {
        if (error.code !== "ENOENT") throw error;
    });
    assert.equal(await downloaded(), undefined);
    await devtools.evaluate("document.querySelector('#artifact-save').click()");
    await waitFor("浏览器收到单个托管文本文件", downloaded);
    assert.equal(await downloaded(), noteText);
    const current = await devtools.evaluate("document.querySelector('#active-id').textContent");
    await devtools.evaluate("document.querySelector('#session-title').value = '第二个会话'; document.querySelector('#create-session').requestSubmit()");
    await waitFor("切换会话清理产物正文", () => devtools.evaluate(
        `document.querySelector('#active-id').textContent !== ${JSON.stringify(current)}`
        + " && document.querySelector('#artifact-preview').hidden"
        + " && document.querySelector('#artifact-preview-text').textContent === ''"
        + " && document.querySelector('#artifact-save').hidden",
    ));
}

async function exerciseMaintenanceView(devtools, runtime) {
    await waitFor("回环收件箱载入", () => devtools.evaluate("!document.querySelector('#notifications-show').disabled"));
    await devtools.evaluate("document.querySelector('#notifications-show').click()");
    await waitFor("通知绑定解析为审批入口", () => devtools.evaluate(
        "document.querySelector('#notifications-list button')?.textContent === '前往审批'",
    ));
    await devtools.evaluate("document.querySelector('#notifications-list button').click()");
    await waitFor("通知跳转后聚焦匹配的审批", () => devtools.evaluate(
        "document.activeElement.id === 'approval-title' && !document.querySelector('#session').hidden",
    ));
    assert.equal(runtime.commands.length, 0);

    runtime.enterMaintenance();
    await devtools.evaluate("document.querySelector('#refresh-status').click()");
    await waitFor("服务切换为只读维护", () => devtools.evaluate(
        "!document.querySelector('#maintenance-panel').hidden && document.querySelector('#create-session').hidden"
        + " && document.querySelector('#approval-allow').disabled",
    ));
    await devtools.evaluate(
        "document.querySelector('#session-title').value = '只读时禁止创建'; document.querySelector('#create-session').requestSubmit()",
    );
    assert.equal(runtime.recoveryReads(), 0);
    await devtools.evaluate("document.querySelector('#maintenance-refresh').click()");
    await waitFor("凭据不足时提示原生诊断入口", () => devtools.evaluate(
        "document.querySelector('#maintenance-report').textContent.includes('原生客户端')",
    ));
    assert.equal(await devtools.evaluate("document.body.textContent.includes('fixture-local-internal-path')"), false);
    assert.equal(runtime.commands.length, 0);
    assert.equal(runtime.recoveryReads(), 1);
}

test("Web 接收审批导航并在服务进入只读维护时阻止写入",
    { skip: !browser, timeout: 20_000 }, t => exerciseWorkspace(t, { maintenanceView: true }));

async function interceptBackupRequest(devtools) {
    await devtools.evaluate(`(() => {
        const original = window.fetch;
        window.fetch = (url, options) => {
            if (!window.holdNextBackup || !String(url).endsWith('/fixture-session/backup')) return original(url, options);
            window.holdNextBackup = false;
            window.heldBackupSignal = options.signal;
            // 模拟已经进入浏览器的旧回执，即使中止也允许它迟到。
            return new Promise(resolve => window.deliverOldBackup = () => resolve(Response.json({
                last_successful_full_backup_unix_seconds: ${backupCompletedAt},
                recoverable_cursor: 'fixture-session:0', current_cursor: 'fixture-session:1',
                possible_event_loss_window: { earliest_unix_millis: ${uncoveredStart}, latest_unix_millis: ${uncoveredEnd} },
            })));
        };
    })()`);
}

async function exerciseBackupFault(devtools, runtime) {
    const backupPanel = "document.querySelector('#session-backup')";
    await waitFor("首次显示已验证的备份位置", () => devtools.evaluate(
        `${backupPanel}.textContent.includes('已覆盖当前事件')`,
    ));
    await devtools.evaluate("window.holdNextBackup = true");
    runtime.publish("SessionArchived", { session_id: "fixture-session", state: "Archived", state_version: 1 });
    await waitFor("事件推进后开始读取新版备份位置", () => devtools.evaluate("Boolean(window.deliverOldBackup)"));

    runtime.enterMaintenance(true);
    await devtools.evaluate("document.querySelector('#refresh-status').click()");
    await waitFor("主库故障取消在途请求，仅展示已验证的备份位置", () => devtools.evaluate(
        "window.heldBackupSignal.aborted && document.querySelector('#maintenance-refresh').hidden"
        + " && !document.querySelector('#refresh-status').disabled"
        + ` && ${backupPanel}.textContent.includes('可恢复事件序号 0')`
        + ` && ${backupPanel}.textContent.includes('主库事件序号 未知')`,
    ));
    await devtools.evaluate("window.deliverOldBackup(); new Promise(resolve => setTimeout(resolve, 0))");
    assert.equal(await devtools.evaluate(`${backupPanel}.querySelectorAll('time').length`), 0);
    assert.match(await devtools.evaluate(`${backupPanel}.textContent`), /主库事件序号 未知/);

    runtime.reopenPrimary();
    await devtools.evaluate("document.querySelector('#refresh-status').click()");
    await waitFor("服务恢复可写后重新获取主库位置及未覆盖区间", () => devtools.evaluate(
        `${backupPanel}.textContent.includes('主库事件序号 1') && ${backupPanel}.querySelectorAll('time').length === 2`,
    ));
}

test("Web 在主库故障时撤销旧备份查询，并在服务恢复后更新主库位置",
    { skip: !browser, timeout: 20_000 }, t => exerciseWorkspace(t, { backupFault: true }));

async function exerciseSessionRecovery(devtools, runtime) {
    const open = id => devtools.evaluate(`
        document.querySelector('#session-id').value = ${JSON.stringify(id)};
        document.querySelector('#open-session').requestSubmit();
    `);
    await open("isolated");
    await waitFor("Web 停止隔离会话的订阅并展示复验指引", () => devtools.evaluate(
        "document.querySelector('#session-recovery-detail').textContent.includes('事件序号不连续')"
        + " && document.querySelector('#session').hidden && document.querySelector('#turn-controls').disabled"
        + " && document.querySelector('#maintenance-panel').hidden && !document.querySelector('#create-session').hidden",
    ));
    assert.equal(await devtools.evaluate("document.body.textContent.includes('private-recovery-error')"), false);
    await open("fixture-session");
    await waitFor("健康会话仍可打开和提交 Turn", () => devtools.evaluate(
        "document.querySelector('#session-recovery').hidden && !document.querySelector('#session').hidden"
        + " && document.querySelector('#active-id').textContent === 'fixture-session'"
        + " && !document.querySelector('#turn-controls').disabled",
    ));
    assert.equal(runtime.quarantinedAttempts(), 1);
    assert.equal(runtime.commands.length, 0);
}

test("Web 将会话隔离与服务维护分开，仍可切换到健康会话",
    { skip: !browser, timeout: 20_000 }, t => exerciseWorkspace(t, { sessionRecovery: true }));

test("真实兑码设备优先订阅 WebSocket，HTTP 审批续跑并下载会话产物",
    { skip: !browser || !serverBinary, timeout: 30_000 }, t => exerciseWorkspace(t, { realApproval: true }));

test("普通浏览器设备从会话审批事件读取摘要并提交三种决定",
    { skip: !browser, timeout: 20_000 }, t => exerciseWorkspace(t, { bootstrap: true, approving: true }));

test("真实浏览器按实际修订预览并确认签名插件升级、回滚和停用",
    { skip: !browser, timeout: 20_000 }, t => exerciseWorkspace(t, { bootstrap: true, managingPlugins: true }));

test("网页通过真实浏览器连接、创建会话、提交、接收事件并取消 Turn",
    { skip: !browser, timeout: 20_000 }, t => exerciseWorkspace(t));

test("真实浏览器提交 v2 prompt 后停止当前运行",
    { skip: !browser, timeout: 20_000 }, t => exerciseWorkspace(t, { promptAbort: true }));

test("实际服务关闭 SSE 时，网页继续通过 HTTP 接收相同持久事实",
    { skip: !browser || !serverBinary, timeout: 20_000 }, t => exerciseWorkspace(t, { polling: true }));

test("真实浏览器按完成事件读取纯文本正文，重新打开后可从快照恢复",
    { skip: !browser || !serverBinary, timeout: 20_000 }, t => exerciseWorkspace(t, { withOutput: true }));

test("真实浏览器兑换一次性连接码，使用 CSRF proof 创建会话和控制 Turn",
    { skip: !browser, timeout: 20_000 }, t => exerciseWorkspace(t, { bootstrap: true }));

test("真实浏览器通过独立确认删除新建会话",
    { skip: !browser || !serverBinary, timeout: 20_000 }, t => exerciseWorkspace(t, { deleting: true }));

test("真实浏览器在独立确认后下载会话 ZIP",
    { skip: !browser || !serverBinary, timeout: 20_000 }, t => exerciseWorkspace(t, { exporting: true }));

test("真实浏览器设备确认、校验并保存脱敏诊断包",
    { skip: !browser || !serverBinary, timeout: 20_000 }, t => exerciseWorkspace(t, { diagnosticExport: true }));

test("真实浏览器设备可注销本次兑换的短期凭据",
    { skip: !browser || !serverBinary, timeout: 20_000 }, t => exerciseWorkspace(t, { credentialLogout: true }));

test("可信启动器在真实浏览器二次确认并创建已验证的全量备份",
    { skip: !browser || !serverBinary, timeout: 30_000 }, t => exerciseWorkspace(t, { manualBackup: true }));

test("可信启动器在状态面板确认后由实际服务完成排空",
    { skip: !browser || !serverBinary, timeout: 20_000 }, t => exerciseWorkspace(t, { stopping: true }));

test("真实浏览器在状态面板检查已登记的本机组件",
    { skip: !browser || !serverBinary, timeout: 20_000 }, t => exerciseWorkspace(t, { manualHealth: true }));

test("真实浏览器单独显示手动探测的模型依赖结果",
    { skip: !browser, timeout: 20_000 }, t => exerciseWorkspace(t, { modelHealthFixture: true }));

test("回环 HTTP 兑换一次性连接码，并用兑换的凭据创建会话", async t => {
    const { server, origin, commands, exchanges } = await mockRuntime(true);
    t.after(() => {
        server.close();
        server.closeAllConnections();
    });
    const fetchLocal = (path, options) => {
        const headers = new Headers(options.headers);
        // Node 不会自动添加浏览器同源 POST 的 Origin 头。
        if (options.method === "POST") headers.set("Origin", origin);
        return fetch(new URL(path, origin), { ...options, headers });
    };
    const client = await ApiClient.redeem("fixture-device", browserNonce, undefined, fetchLocal);
    const command = { request_id: "fixture-request", idempotency_key: "fixture-key" };
    assert.equal((await client.status()).status, "ready");
    assert.equal((await client.createSession("引导会话", command)).session_id, "fixture-session");
    assert.equal(commands[0].idempotency_key, command.idempotency_key);
    await assert.rejects(ApiClient.redeem("fixture-device", browserNonce, undefined, fetchLocal), { status: 401 });
    assert.equal(exchanges.length, 2);
    assert.ok(exchanges.every(exchange => exchange.search === ""));
    client.close();
});
