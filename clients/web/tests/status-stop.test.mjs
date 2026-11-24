import test from "node:test";
import assert from "node:assert/strict";
import { ApiClient } from "../api.mjs";

test("停止服务使用受保护的同源写请求并区分已接收与已停止", async () => {
    const api = new ApiClient("launcher-token", async (path, options) => {
        assert.equal(path, "/api/v1/status/stop");
        assert.equal(options.method, "POST");
        assert.equal(options.headers.get("authorization"), "Bearer launcher-token");
        assert.equal(options.mode, "same-origin");
        assert.deepEqual(JSON.parse(options.body), { confirm: true });
        return new Response(null, { status: 202 });
    });
    await api.stopService();
    const invalid = new ApiClient("launcher-token", async () => new Response(null, { status: 200 }));
    await assert.rejects(invalid.stopService(), /无效的停机回执/);
});
