import assert from "node:assert/strict";
import test from "node:test";
import { ApiClient, ApiError } from "../api.mjs";

const pluginId = "vendor/example";
const digest = "a".repeat(64);
const activeDigest = "b".repeat(64);
const token = "c".repeat(64);
const csrf = "d".repeat(64);
const command = { request_id: "request", idempotency_key: "idem" };
const json = (data, status = 200) => new Response(JSON.stringify(data), { status });

test("插件管理使用编码路径，同源认证和同一份确认命令", async () => {
    const changes = [];
    const current = {
        plugin_id: pluginId, revision: 8,
        active_version: "1.0.0", active_package_sha256: activeDigest,
        previous_version: null, previous_package_sha256: null,
    };
    const api = await ApiClient.redeem("fixture", token, undefined, async (path, options) => {
        assert.equal(options.mode, "same-origin");
        assert.equal(options.redirect, "error");
        if (path === "/api/v1/auth/browser/redeem") {
            return json({ token, csrf_token: csrf, expires_at: 2_000_000_000 });
        }
        assert.equal(options.headers.get("authorization"), `Bearer ${token}`);
        if (options.method === "GET") {
            assert.equal(path, "/api/v1/plugins/vendor%2Fexample/runtime");
            assert.equal(options.headers.get("x-codeagent-csrf"), null);
            return json(current);
        }
        assert.equal(path, "/api/v1/plugins/vendor%2Fexample/upgrade");
        assert.equal(options.headers.get("x-codeagent-csrf"), csrf);
        const body = JSON.parse(options.body);
        changes.push(body);
        const identity = {
            plugin_id: pluginId, action: "upgrade",
            target_version: "2.0.0", package_sha256: digest,
        };
        if (!body.confirmation_token) return json({
            ...identity, state: "confirmation_required", revision: 8,
            confirmation_token: "e".repeat(64), expires_at_unix_seconds: 2_000_000_000,
            requires_state_migration: true,
        }, 202);
        return json({
            ...identity, state: "applied", revision: 9,
            active_version: "2.0.0", active_package_sha256: digest,
            previous_version: current.active_version, previous_package_sha256: activeDigest,
        }, 202);
    });
    assert.equal((await api.pluginRuntime(pluginId)).revision, 8);
    const input = { expectedRevision: 8, targetVersion: "2.0.0", packageSha256: digest, command };
    const preview = await api.pluginChange(pluginId, "upgrade", input);
    assert.equal(preview.state, "confirmation_required");
    assert.equal(preview.requires_state_migration, true);
    assert.equal(changes.length, 1);
    const applied = await api.pluginChange(pluginId, "upgrade", { ...input, token: preview.confirmation_token });
    assert.equal(applied.revision, 9);
    assert.deepEqual(changes[1], { ...changes[0], confirmation_token: "e".repeat(64) });
});

test("插件预览拒绝非布尔的迁移提示", async () => {
    const api = new ApiClient("secret", async () => json({
        plugin_id: pluginId, action: "upgrade", target_version: "2.0.0", package_sha256: digest,
        state: "confirmation_required", revision: 8, confirmation_token: token,
        expires_at_unix_seconds: 2_000_000_000, requires_state_migration: "false",
    }, 202));
    await assert.rejects(api.pluginChange(pluginId, "upgrade", {
        expectedRevision: 8, targetVersion: "2.0.0", packageSha256: digest, command,
    }), /无效的插件操作回执/);
});

test("插件 GET 验证只读 Worker 熔断观测", async () => {
    const selection = {
        plugin_id: pluginId, revision: 0, active_version: "1.0.0", active_package_sha256: activeDigest,
        previous_version: null, previous_package_sha256: null,
    };
    const window = { state: "unhealthy", breaker: "open", window_seconds: 300, samples: 2,
        error_rate_basis_points: 5000, p95_latency_ms: 21, baseline_latency_ms: null };
    const health = { managed: false, connection: "ready", window };
    const api = (worker_health) => new ApiClient("secret", async () => json({ ...selection, worker_health }));
    assert.deepEqual((await api(health).pluginRuntime(pluginId)).worker_health, health);
    for (const invalid of [
        { ...health, connection: "unavailable" },
        { ...health, managed: "false" },
        { ...health, window: { ...window, breaker: "closed" } },
        { ...health, window: { ...window, error_rate_basis_points: 10001 } },
    ]) {
        await assert.rejects(api(invalid).pluginRuntime(pluginId), /无效的插件/);
    }
});

test("插件 GET 仅接受与选版一致的 WASI 资源观测", async () => {
    const selection = {
        plugin_id: pluginId, revision: 0, active_version: "1.0.0", active_package_sha256: activeDigest,
        previous_version: null, previous_package_sha256: null,
    };
    const health = { managed: false, state: "unhealthy", exhausted_resource: "memory" };
    const api = (change) => new ApiClient("secret", async () => json({ ...selection, wasi_health: health, ...change }));
    assert.deepEqual((await api({}).pluginRuntime(pluginId)).wasi_health, health);
    assert.equal((await api({ wasi_health: undefined }).pluginRuntime(pluginId)).wasi_health, undefined);
    for (const change of [
        { revision: 2 },
        { worker_health: { managed: false, connection: "ready" } },
        { wasi_health: { ...health, exhausted_resource: "concurrency" } },
        { wasi_health: { ...health, exhausted_resource: null } },
        { wasi_health: { ...health, state: "ready" } },
        { wasi_health: { ...health, state: "not_selected", exhausted_resource: null } },
    ]) {
        await assert.rejects(api(change).pluginRuntime(pluginId), /无效的插件/);
    }
});

test("Worker 进程观测允许真实零值和部分样本，拒绝错误字段及不就绪实例", async () => {
    const selection = {
        plugin_id: pluginId, revision: 0, active_version: "1.0.0",
        active_package_sha256: activeDigest, previous_version: null, previous_package_sha256: null,
    };
    const api = (resources, connection = "ready") => new ApiClient("secret", async () => json({
        ...selection, worker_health: { managed: false, connection, resources },
    }));
    for (const readings of [{ cpu_millis: 0, resident_memory_bytes: 4_194_304 },
        { disk_used_bytes: 16_384, active_calls: 0 }]) {
        assert.deepEqual((await api(readings).pluginRuntime(pluginId)).worker_health.resources, readings);
    }
    for (const [readings, connection] of [
        [null], [[]], [{}], [{ cpu_millis: -1 }], [{ resident_memory_bytes: "4096" }],
        [{ active_calls: 0.5 }], [{ disk_used_bytes: Number.MAX_SAFE_INTEGER + 1 }],
        [{ cpu_millis: 0, unexpected: 1 }], [{ cpu_millis: 0 }, "unavailable"],
    ]) {
        await assert.rejects(api(readings, connection).pluginRuntime(pluginId), /无效的插件/);
    }
});

test("Worker 最近故障只接受与选版一致的固定分类、来源和时间", async () => {
    const selection = {
        plugin_id: pluginId, revision: 2, active_version: "1.0.0",
        active_package_sha256: activeDigest, previous_version: null, previous_package_sha256: null,
    };
    const sample = { code: "transport_unavailable", origin: "host", observed_at_unix_seconds: 1_700_000_000 };
    const api = (last_fault, connection = "ready") => new ApiClient("secret", async () => json({
        ...selection, ...(connection === "not_selected" ? { active_version: null, active_package_sha256: null } : {}),
        worker_health: { managed: true, connection, last_fault },
    }));
    for (const connection of ["ready", "unavailable"]) {
        assert.deepEqual((await api(sample, connection).pluginRuntime(pluginId)).worker_health.last_fault, sample);
    }
    const extended = await api({ ...sample, future_observation: { message: "C:\\private\\worker.exe" } }).pluginRuntime(pluginId);
    assert.equal(extended.worker_health.last_fault.code, sample.code);
    const guest = { code: "invocation_failed", origin: "guest", observed_at_unix_seconds: 0 };
    assert.deepEqual((await api(guest).pluginRuntime(pluginId)).worker_health.last_fault, guest);
    for (const [fault, connection] of [
        [sample, "not_selected"], [null], [[]], [{ ...sample, code: "arbitrary_text" }],
        [{ ...sample, origin: "guest" }], [{ ...guest, origin: "host" }],
        [{ ...sample, observed_at_unix_seconds: -1 }],
        [{ ...sample, observed_at_unix_seconds: 8_640_000_000_001 }],
        [{ ...sample, observed_at_unix_seconds: 1.25 }],
    ]) {
        await assert.rejects(api(fault, connection).pluginRuntime(pluginId), error =>
            /无效的插件/.test(error.message) && !/private/.test(error.message));
    }
});

test("Worker 装配状态和计数必须一致，实例未就绪时不接受依赖观测", async () => {
    const pin = { plugin_id: pluginId, revision: 2, active_version: "1.0.0",
        active_package_sha256: activeDigest, previous_version: null, previous_package_sha256: null };
    const api = (dependencies, connection = "ready") => new ApiClient("secret", async () => json({
        ...pin, worker_health: { managed: true, connection, dependencies },
    }));
    const satisfied = { state: "satisfied", bound_services: 0, missing_optional_services: 0 };
    const degraded = { state: "degraded", bound_services: 3, missing_optional_services: 2 };
    for (const value of [satisfied, degraded]) {
        assert.deepEqual((await api(value).pluginRuntime(pluginId)).worker_health.dependencies, value);
    }
    const extended = await api({ ...degraded, future_diagnostic: "private" }).pluginRuntime(pluginId);
    assert.equal(extended.worker_health.dependencies.missing_optional_services, 2);
    for (const [value, connection] of [
        [null], [[]], [{}], [{ ...satisfied, state: "unknown" }], [{ ...satisfied, missing_optional_services: 1 }],
        [{ ...degraded, missing_optional_services: 0 }], [{ ...degraded, bound_services: 2 ** 32 }],
        [{ ...satisfied, bound_services: -1 }], [{ ...degraded, missing_optional_services: 0.5 }],
        [satisfied, "unavailable"],
    ]) {
        await assert.rejects(api(value, connection).pluginRuntime(pluginId), /无效的插件/);
    }
});

test("先拒绝非法操作、版本和摘要，再拒绝不同修订或版本的回执", async () => {
    const input = { expectedRevision: 8, targetVersion: "2.0.0", packageSha256: digest, command };
    const noFetch = new ApiClient("secret", () => assert.fail("invalid requests must not be sent"));
    await assert.rejects(noFetch.pluginRuntime(".."), /插件标识/);
    await assert.rejects(noFetch.pluginChange(pluginId, "../disable", input), /无效/);
    await assert.rejects(noFetch.pluginChange(pluginId, "upgrade", { ...input, targetVersion: "" }), /无效/);
    await assert.rejects(noFetch.pluginChange(pluginId, "upgrade", { ...input, packageSha256: "a".repeat(12) }), /无效/);
    await assert.rejects(noFetch.pluginChange(pluginId, "upgrade", { ...input, expectedRevision: Infinity }), /无效/);
    const receipt = {
        plugin_id: pluginId, action: "disable", target_version: "2.0.0", package_sha256: digest,
        state: "applied", revision: 9, active_version: null, active_package_sha256: null,
        previous_version: "2.0.0", previous_package_sha256: digest,
    };
    for (const changes of [{ revision: 8 }, { target_version: "1.0.0" }, { active_version: "2.0.0", active_package_sha256: digest }]) {
        const api = new ApiClient("secret", async () => json({ ...receipt, ...changes }, 202));
        await assert.rejects(api.pluginChange(pluginId, "disable", { ...input, token }), /无效的插件操作回执/);
    }
});

test("插件管理 HTTP 503 区分明确终结、可重试和缺失 retryable 字段", async () => {
    const input = {
        expectedRevision: 8, targetVersion: "2.0.0", packageSha256: digest, command, token,
    };
    const bodies = [{ retryable: false }, { retryable: true }, {}];
    for (const details of bodies) {
        const api = new ApiClient("secret", async () => json({ code: "unavailable", ...details }, 503));
        await assert.rejects(api.pluginChange(pluginId, "upgrade", input), error => {
            assert.ok(error instanceof ApiError);
            assert.equal(error.status, 503);
            assert.equal(error.retryable, details.retryable === true);
            assert.equal(error.explicitlyNonRetryable, details.retryable === false);
            return true;
        });
    }
});
