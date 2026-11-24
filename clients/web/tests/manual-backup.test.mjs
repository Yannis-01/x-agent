import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import test from "node:test";
import { setImmediate as wait } from "node:timers/promises";
import { ApiClient } from "../api.mjs";
import { bindManualBackup } from "../backup.mjs";

const command = { request_id: "backup-request", idempotency_key: "backup-key" };
const token = "af".repeat(32);
const challenge = { state: "confirmation_required", confirmation_token: token, expires_in_seconds: 60 };
const result = {
    state: "completed", backup_id: `manual-${createHash("sha256").update(command.idempotency_key).digest("hex")}`,
    completed_at_unix_seconds: 1_700_000_000, file_size_bytes: 4096, sha256: "b0".repeat(32),
};

test("备份沿用本机授权、精确命令和专属确认句柄，回执只返回白名单字段", async () => {
    const seen = [];
    const api = new ApiClient("trusted-local", async (url, options) => {
        assert.equal(url, "/api/v1/backups");
        assert.equal(options.method, "POST");
        assert.equal(options.mode, "same-origin");
        assert.equal(options.redirect, "error");
        assert.equal(options.headers.get("Authorization"), "Bearer trusted-local");
        const body = JSON.parse(options.body);
        seen.push(body);
        return Response.json(body.confirmation_token ? { ...result, path: "private-directory" } : challenge,
            { status: 202 });
    });
    const mutating = { ...command };
    const confirmation = await api.prepareBackup(mutating);
    assert.deepEqual(confirmation, { expires_in_seconds: 60 });
    mutating.idempotency_key = "wrong";
    const another = new ApiClient("other-local", () => assert.fail("must not issue a receipt request"));
    await assert.rejects(another.confirmBackup(confirmation), /连接/);
    assert.deepEqual(await api.confirmBackup(confirmation), result);
    assert.deepEqual(seen, [command, { ...command, confirmation_token: token }]);
});

test("拒绝错误的备份标识、摘要、大小和过长确认有效期", async () => {
    for (const response of [{ ...result, backup_id: `manual-${"c0".repeat(32)}` },
        { ...result, file_size_bytes: 0 }, { ...result, sha256: "bad" }]) {
        const api = new ApiClient("trusted-local", async (_, options) => Response.json(
            JSON.parse(options.body).confirmation_token ? response : challenge, { status: 202 }));
        await assert.rejects(api.confirmBackup(await api.prepareBackup(command)), /回执/);
    }
    const api = new ApiClient("trusted-local", async () => Response.json(
        { ...challenge, expires_in_seconds: 61 }, { status: 202 }));
    await assert.rejects(api.prepareBackup(command), /确认/);
});

class Control extends EventTarget {
    hidden = false;
    disabled = false;
    open = false;
    textContent = "";
    showModal() { this.open = true; }
    close() { this.open = false; }
}

function dashboard(api) {
    const nodes = new Map();
    const ui = new Proxy({}, { get(_, id) {
        if (!nodes.has(id)) nodes.set(id, new Control());
        return nodes.get(id);
    } });
    let connection = { api };
    let id = 0;
    const controls = bindManualBackup(ui, {
        getConnection: () => connection,
        newCommand: () => ({ request_id: `req-${++id}`, idempotency_key: `key-${id}` }),
        onUnauthorized: assert.fail,
    });
    controls.setAvailable(true);
    return { ui, controls, reconnect(next) {
        controls.setAvailable(false);
        connection = { api: next };
        controls.setAvailable(true);
    }, click: async id => {
        ui[id].dispatchEvent(new Event("click"));
        await wait();
    } };
}

test("用户显式确认后才创建备份，结果未知时重试同一确认对象", async () => {
    const opaque = { expires_in_seconds: 60 };
    const calls = [];
    const { ui, click } = dashboard({
        async prepareBackup(command) { calls.push(command); return opaque; },
        async confirmBackup(value) {
            calls.push(value);
            if (calls.length === 2) throw new Error("private-database-path");
            return result;
        },
    });
    await click("manual-backup");
    assert.equal(ui["backup-dialog"].open, true);
    assert.equal(calls.length, 1);
    await click("backup-confirm");
    assert.match(ui["backup-result"].textContent, /重试/);
    assert.doesNotMatch(ui["backup-result"].textContent, /private-database-path/);
    await click("backup-confirm");
    assert.equal(calls[1], opaque);
    assert.equal(calls[2], opaque);
    assert.match(ui["backup-result"].textContent, /4096/);
    assert.ok(ui["backup-result"].textContent.includes(result.backup_id));
    assert.equal(ui["backup-confirm"].hidden, true);
});

test("旧连接的迟到确认不能替换新连接的确认状态", async () => {
    let release;
    let staleSignal;
    const old = new Promise(resolve => { release = resolve; });
    let oldDiscarded = 0;
    const { ui, click, reconnect } = dashboard({
        prepareBackup(_, signal) { staleSignal = signal; return old; },
        discardBackupConfirmation() { oldDiscarded++; },
    });
    await click("manual-backup");
    const fresh = { expires_in_seconds: 30 };
    reconnect({
        async prepareBackup() { return fresh; },
        async confirmBackup(confirmation) { assert.equal(confirmation, fresh); return result; },
    });
    await click("manual-backup");
    assert.match(ui["backup-result"].textContent, /30 秒/);
    release({ expires_in_seconds: 60 });
    await wait();
    assert.equal(staleSignal.aborted, true);
    assert.equal(oldDiscarded, 1);
    assert.match(ui["backup-result"].textContent, /30 秒/);
    await click("backup-confirm");
    assert.match(ui["backup-result"].textContent, /备份已验证/);
});

test("进入维护或断开时中止界面操作并忽略迟到回执", async () => {
    let resolve;
    let signal;
    const pending = new Promise(done => { resolve = done; });
    const { ui, click, controls } = dashboard({
        async prepareBackup() { return { expires_in_seconds: 60 }; },
        confirmBackup(_, passed) { signal = passed; return pending; },
    });
    await click("manual-backup");
    await click("backup-confirm");
    controls.setAvailable(false);
    assert.equal(signal.aborted, true);
    assert.equal(ui["backup-dialog"].open, false);
    assert.equal(ui["manual-backup"].hidden, true);
    resolve(result);
    await wait();
    assert.equal(ui["backup-result"].textContent, "");
});
