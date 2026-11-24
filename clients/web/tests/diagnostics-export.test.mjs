import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import test from "node:test";
import { setImmediate as wait } from "node:timers/promises";
import { ApiClient } from "../api.mjs";
import { bindDiagnosticExport } from "../diagnostics.mjs";

const command = { request_id: "request", idempotency_key: "key" };
const token = "a1".repeat(32);
const handle = "ba".repeat(32);
const path = `/api/v1/diagnostics/exports/${handle}`;
const expiry = 2_000_000_000;
const zip = new Uint8Array([80, 75, 3, 4, 0, 7]);
const ready = { state: "ready", export_id: handle, download_path: path, size_bytes: zip.length,
    sha256: createHash("sha256").update(zip).digest("hex"), expires_at_unix_seconds: expiry };

const archive = (bytes = zip, extra = {}) =>
    new Response(bytes, { headers: { "Content-Type": "application/zip", ...extra } });

test("浏览器引导凭据确认诊断包并通过固定同源 API 校验 ZIP", async () => {
    const seen = [];
    const credentials = { token: "aa".repeat(32), csrf_token: "bb".repeat(32), expires_at: expiry };
    const api = await ApiClient.redeem("local", "cc".repeat(32), undefined, async (url, options) => {
        assert.equal(options.mode, "same-origin");
        assert.equal(options.redirect, "error");
        assert.equal(options.credentials, "omit");
        assert.equal(options.cache, "no-store");
        if (url.endsWith("/browser/redeem")) return Response.json(credentials);
        assert.equal(options.headers.get("Authorization"), `Bearer ${credentials.token}`);
        if (options.method === "GET") {
            assert.equal(url, path);
            assert.equal(options.headers.get("Accept"), "application/zip");
            assert.equal(options.headers.has("X-CodeAgent-CSRF"), false);
            return archive();
        }
        assert.equal(url, "/api/v1/diagnostics/export");
        assert.equal(options.headers.get("X-CodeAgent-CSRF"), credentials.csrf_token);
        const body = JSON.parse(options.body);
        seen.push(body);
        return Response.json(body.confirmation_token ? ready : {
            state: "confirmation_required", confirmation_token: token, expires_at_unix_seconds: expiry,
        }, { status: 202 });
    });
    const preview = await api.diagnosticExport(command);
    const receipt = await api.diagnosticExport(command, preview.confirmation_token);
    const blob = await api.downloadDiagnosticExport(receipt);
    assert.deepEqual(new Uint8Array(await blob.arrayBuffer()), zip);
    assert.deepEqual(seen, [command, { ...command, confirmation_token: token }]);
});

test("拒绝跨源、路径歧义及无效回执，下载请求未发出", async () => {
    let requests = 0;
    const api = new ApiClient("test-bearer", async () => { requests++; return archive(); });
    for (const invalid of [
        { download_path: `https://example.invalid${path}` },
        { download_path: `//example.invalid${path}` },
        { download_path: `${path}?extra=1` },
        { download_path: `${path}/../${handle}` },
        { export_id: "a/../b" }, { size_bytes: 128 * 1024 + 1 }, { size_bytes: 0 },
        { sha256: "not-a-digest" }, { expires_at_unix_seconds: 0 },
    ]) {
        await assert.rejects(api.downloadDiagnosticExport({ ...ready, ...invalid }), /无效/);
    }
    assert.equal(requests, 0);
});

test("拒绝长度、ZIP 格式或实际 SHA-256 不匹配的归档", async () => {
    for (const [response, receipt, error] of [
        [archive(zip.subarray(0, 4)), ready, /长度/],
        [archive(new Uint8Array(zip.length + 1)), ready, /长度/],
        [archive(zip, { "Content-Length": "5" }), ready, /长度/],
        [archive(new Uint8Array(zip.length)), ready, /格式/],
        [archive(new Uint8Array([80, 75, 3, 4, 0, 8])), ready, /SHA-256/],
        [new Response(zip, { headers: { "Content-Type": "text/html" } }), ready, /无效/],
    ]) {
        const api = new ApiClient("test-bearer", async () => response);
        await assert.rejects(api.downloadDiagnosticExport(receipt), error);
    }
});

class Control extends EventTarget {
    disabled = false;
    hidden = false;
    open = false;
    close() { this.open = false; }
    showModal() { this.open = true; }
    removeAttribute(name) { delete this[name]; }
}

function dashboard(api) {
    const nodes = new Map();
    const ui = new Proxy({}, { get(_, id) {
        if (!nodes.has(id)) nodes.set(id, new Control());
        return nodes.get(id);
    } });
    const connection = { api };
    const controls = bindDiagnosticExport(ui, () => connection, () => command, assert.fail);
    controls.setAvailable(true);
    return { ui, controls, click: async id => {
        ui[id].dispatchEvent(new Event("click"));
        await wait();
    } };
}

test("诊断包必须显式确认，断线后回收已核验的本机保存地址", async () => {
    const calls = [];
    const api = {
        diagnosticExport(command, confirm, signal) {
            assert.equal(signal.aborted, false);
            calls.push([command, confirm]);
            return Promise.resolve(confirm ? ready : { confirmation_token: token });
        },
        downloadDiagnosticExport(receipt) {
            calls.push(receipt);
            return Promise.resolve(new Blob([zip], { type: "application/zip" }));
        },
    };
    const { ui, click, controls } = dashboard(api);
    await click("diagnostics-export");
    assert.equal(ui["diagnostics-dialog"].open, true);
    assert.equal(ui["diagnostics-save"].hidden, true);
    assert.deepEqual(calls, [[command, undefined]]);
    await click("diagnostics-confirm");
    const localAddress = ui["diagnostics-save"].href;
    assert.equal(ui["diagnostics-save"].hidden, false);
    assert.match(localAddress, /^blob:/);
    assert.deepEqual(calls, [[command, undefined], [command, token], ready]);
    assert.deepEqual(new Uint8Array(await (await fetch(localAddress)).arrayBuffer()), zip);
    controls.reset();
    assert.equal(ui["diagnostics-dialog"].open, false);
    assert.equal(ui["diagnostics-save"].hidden, true);
    await assert.rejects(fetch(localAddress));
});

test("取消已确认但尚未完成的诊断包读取，迟到结果无法发布保存地址", async () => {
    let response;
    const pending = new Promise(resolve => { response = resolve; });
    let readSignal;
    const { ui, click } = dashboard({
        diagnosticExport: async (_, confirm) => confirm ? ready : { confirmation_token: token },
        downloadDiagnosticExport: async (_, signal) => { readSignal = signal; return pending; },
    });
    await click("diagnostics-export");
    await click("diagnostics-confirm");
    assert.ok(readSignal);
    await click("diagnostics-cancel");
    assert.equal(readSignal.aborted, true);
    response(new Blob([zip], { type: "application/zip" }));
    await wait();
    assert.equal(ui["diagnostics-dialog"].open, false);
    assert.equal(ui["diagnostics-save"].hidden, true);
});

test("诊断包下载中断时保留已确认的命令，重试后才允许保存", async () => {
    const submissions = [];
    let failDownload = true;
    const { ui, click, controls } = dashboard({
        diagnosticExport: async (identity, confirmation) => {
            submissions.push([identity, confirmation]);
            return confirmation ? ready : { confirmation_token: token };
        },
        downloadDiagnosticExport: async () => {
            if (failDownload) throw new Error("连接已中断");
            return new Blob([zip], { type: "application/zip" });
        },
    });
    await click("diagnostics-export");
    await click("diagnostics-confirm");
    assert.match(ui["diagnostics-status"].textContent, /重试/);
    assert.equal(ui["diagnostics-save"].hidden, true);
    failDownload = false;
    await click("diagnostics-confirm");
    assert.deepEqual(submissions, [[command, undefined], [command, token], [command, token]]);
    assert.equal(ui["diagnostics-save"].hidden, false);
    controls.reset();
});
