import assert from "node:assert/strict";
import test from "node:test";
import { ApiClient } from "../api.mjs";

test("浏览器注销只提交当前凭据及同源 CSRF，不接受目标令牌", async () => {
    const token = "a1".repeat(32);
    const csrf = "b2".repeat(32);
    const seen = [];
    const api = await ApiClient.redeem("browser", "c3".repeat(32), undefined, async (url, options) => {
        if (url.endsWith("/browser/redeem")) {
            return Response.json({ token, csrf_token: csrf, expires_at: 2_000_000_000 });
        }
        seen.push(url);
        assert.equal(options.redirect, "error");
        assert.equal(options.mode, "same-origin");
        assert.equal(options.headers.get("Authorization"), `Bearer ${token}`);
        assert.equal(options.headers.get("X-CodeAgent-CSRF"), csrf);
        assert.equal(options.method, "POST");
        assert.deepEqual(JSON.parse(options.body), {});
        return new Response(null, { status: 204 });
    });
    await api.logout();
    assert.deepEqual(seen, ["/api/v1/auth/logout"]);
});
