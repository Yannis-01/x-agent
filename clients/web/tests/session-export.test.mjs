import assert from "node:assert/strict";
import test from "node:test";
import { ApiClient } from "../api.mjs";

const command = { request_id: "request", idempotency_key: "key" };
const token = "a1".repeat(32);
const handle = "ba".repeat(32);
const zip = new Uint8Array([80, 75, 3, 4]);
const expiry = 2_000_000_000;

test("导出确认复用命令，下载只访问同源会话句柄", async () => {
    const seen = [];
    const api = new ApiClient("test-bearer", async (url, options) => {
        assert.equal(options.redirect, "error");
        assert.equal(options.headers.get("Authorization"), "Bearer test-bearer");
        if (options.method === "GET") {
            assert.equal(url, `/api/v1/sessions/demo%2Fbranch/exports/${handle}`);
            assert.equal(options.headers.get("Accept"), "application/zip");
            return new Response(zip, { headers: { "Content-Type": "application/zip" } });
        }
        assert.equal(url, "/api/v1/sessions/demo%2Fbranch/export");
        const body = JSON.parse(options.body);
        seen.push(body);
        const receipt = body.confirmation_token
            ? { state: "ready", state_version: 2, export_id: handle, size_bytes: zip.length,
                download_path: "https://example.invalid", expires_at_unix_seconds: expiry }
            : { state: "confirmation_required", state_version: 2, confirmation_token: token,
                expires_at_unix_seconds: expiry };
        return Response.json({ session_id: "demo/branch", ...receipt }, { status: 202 });
    });
    const preview = await api.sessionExport("demo/branch", 2, command);
    const ready = await api.sessionExport("demo/branch", 2, command, preview.confirmation_token);
    const body = await api.downloadSessionExport("demo/branch", ready);
    assert.deepEqual(new Uint8Array(await body.arrayBuffer()), zip);
    assert.deepEqual(seen, [
        { ...command, state_version: 2 },
        { ...command, state_version: 2, confirmation_token: token },
    ]);
});

test("下载体超出回执长度时丢弃导出", async () => {
    const api = new ApiClient("test-bearer", async () =>
        new Response(zip, { headers: { "Content-Type": "application/zip" } }));
    await assert.rejects(api.downloadSessionExport("demo", {
        session_id: "demo", export_id: handle, size_bytes: 3,
    }), /无效/);
});

test("拒绝其他会话的句柄和伪装成 ZIP 的正文", async () => {
    let reads = 0;
    const api = new ApiClient("test-bearer", async () => {
        reads++;
        return new Response("text", { headers: { "Content-Type": "application/zip" } });
    });
    const receipt = { session_id: "owner", export_id: handle, size_bytes: 4 };
    await assert.rejects(api.downloadSessionExport("another", receipt), /无效/);
    assert.equal(reads, 0);
    await assert.rejects(api.downloadSessionExport("owner", receipt), /无效/);
});
