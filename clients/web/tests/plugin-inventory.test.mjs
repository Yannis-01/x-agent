import assert from "node:assert/strict";
import test from "node:test";
import { setImmediate as wait } from "node:timers/promises";
import { ApiClient, ApiError } from "../api.mjs";
import { bindPluginManagement } from "../plugins.mjs";

const pluginId = "fixture.worker";
const olderDigest = "a".repeat(64);
const targetDigest = "b".repeat(64);
const revokedDigest = "c".repeat(64);
const directoryKey = `plugin-${"d".repeat(64)}`;
const manifest = {
    manifest_version: 1, plugin_id: pluginId, plugin_version: "2.0.0",
    publisher_id: "fixture-publisher", key_id: "fixture-key", runtime_kind: "worker",
    target_platforms: ["windows-x86_64"], artifact_sha256: olderDigest, replace_policy: "allowlisted",
};
const receipt = {
    receipt_version: 1, source: "local_signed_zip", plugin_id: pluginId, version: "2.0.0",
    publisher_id: manifest.publisher_id, key_id: manifest.key_id, runtime_kind: manifest.runtime_kind,
    target_platforms: manifest.target_platforms, manifest_sha256: olderDigest, package_sha256: targetDigest,
    artifact_sha256: olderDigest, signature_sha256: olderDigest,
};
const revoked = { directory_key: directoryKey, kind: "revoked", revocation: {
    plugin_id: pluginId, version: "3.0.0", package_sha256: revokedDigest, revoked_at_unix_seconds: 1_700_000_000,
} };
const accepted = data => Response.json(data);
const full = { configured: true, verified: [{ manifest, receipt }], rejected: [revoked] };
const offline = { configured: false, verified: [], rejected: [] };
const selection = { plugin_id: pluginId, revision: 3, active_version: "1.0.0", active_package_sha256: olderDigest,
    previous_version: null, previous_package_sha256: null };

test("同源授权读取验签目录，核对 Manifest 与签名回执并移除未声明字段", async () => {
    const api = new ApiClient("local-token", async (url, options) => {
        assert.equal(url, "/api/v1/plugins");
        assert.equal(options.method, "GET");
        assert.equal(options.mode, "same-origin");
        assert.equal(options.redirect, "error");
        assert.equal(options.headers.get("Authorization"), "Bearer local-token");
        return accepted({
            ...full, verified: [{ ...full.verified[0], path: "/private" }],
            rejected: [{ ...revoked, revocation: { ...revoked.revocation, reason: "/private" } }],
        });
    });
    const inventory = await api.pluginInventory();
    assert.equal(inventory.configured, true);
    assert.deepEqual(inventory.verified.map(item => [item.pluginId, item.version, item.packageSha256]),
        [[pluginId, "2.0.0", targetDigest]]);
    assert.deepEqual(inventory.rejected.map(item => [item.kind, item.revocation.pluginId, item.revocation.version]),
        [["revoked", pluginId, "3.0.0"]]);
    assert.doesNotMatch(JSON.stringify(inventory), /private|reason/);
});

test("拒绝矛盾清单、错误摘要和包含真实路径的诊断", async () => {
    for (const data of [
        { ...full, configured: false },
        { ...full, verified: [{ receipt, manifest: { ...manifest, plugin_version: "other" } }] },
        { ...full, verified: [{ manifest, receipt: { ...receipt, package_sha256: `${targetDigest}\n` } }] },
        { ...full, verified: [...full.verified, ...full.verified] },
        { ...full, rejected: [{ ...revoked, directory_key: "C:\\private\\plugin" }] },
        { ...full, rejected: [{ ...revoked, kind: "invalid_package" }] },
        { ...full, rejected: [{ ...revoked, revocation: { ...revoked.revocation, version: "2.0.0" } }] },
    ]) {
        const api = new ApiClient("local-token", async () => accepted(data));
        await assert.rejects(api.pluginInventory(), /无效/);
    }
});

class Element extends EventTarget {
    children = [];
    value = "";
    textContent = "";
    open = false;
    hidden = true;
    disabled = false;
    constructor(ownerDocument) { super(); this.ownerDocument = ownerDocument; }
    append(...elements) { this.children.push(...elements); }
    replaceChildren(...elements) { this.children = elements; }
    close() { this.open = false; }
    showModal() { this.open = true; }
    reset() {}
    set innerHTML(_) { assert.fail("目录禁止解析清单里的 HTML"); }
    get fullText() { return this.textContent + this.children.map(child => child.fullText ?? child).join(""); }
}

function workspace(api) {
    const ownerDocument = { createElement: () => new Element(ownerDocument) };
    const elements = new Map();
    const ui = new Proxy({}, { get(_, id) {
        if (!elements.has(id)) elements.set(id, new Element(ownerDocument));
        return elements.get(id);
    } });
    const unauthorized = [];
    let connection = { api };
    const controls = bindPluginManagement(ui, () => connection, error => unauthorized.push(error));
    const switchConnection = next => { connection = { api: next }; };
    const trigger = async (control, event = "click") => {
        if (!control.disabled) control.dispatchEvent(new Event(event, { cancelable: true }));
        await wait();
    };
    return { ui, controls, switchConnection, unauthorized, trigger };
}

const manifestItem = { pluginId, version: "2.0.0", packageSha256: targetDigest,
    runtimeKind: "worker", publisherId: manifest.publisher_id, replaceable: true };
const normalized = { configured: true, verified: [manifestItem], rejected: [{
    kind: "revoked", revocation: { pluginId, version: "3.0.0", packageSha256: revokedDigest, revokedAt: 1_700_000_000 },
}] };

test("点击已验签包可查询并预填版本，由实际回执更新活动和撤销状态", async () => {
    let lists = 0;
    let live = selection;
    const seen = [];
    const view = workspace({
        async pluginInventory() {
            return lists++ === 0 ? normalized : { ...normalized, rejected: [
                ...normalized.rejected, { kind: "revoked", revocation: {
                    pluginId, version: "1.0.0", packageSha256: olderDigest, revokedAt: 1_700_000_001,
                } },
            ] };
        },
        async pluginRuntime(id) { seen.push(id); return live; },
        async pluginChange(_, __, request) {
            if (!request.token) return { confirmation_token: "e".repeat(64), expires_at_unix_seconds: 4_102_444_800 };
            live = { ...live, revision: 4, active_version: "2.0.0", active_package_sha256: targetDigest };
            return live;
        },
    });
    const { ui, trigger } = view;
    await trigger(ui["manage-plugins"]);
    assert.match(ui["plugin-inventory-entries"].fullText, /已验签.*已撤销/);
    let [verified, revoked] = ui["plugin-inventory-entries"].children;
    await trigger(verified.children.at(-1));
    assert.deepEqual(seen, [pluginId]);
    assert.equal(ui["plugin-id"].value, pluginId);
    assert.equal(ui["plugin-target-version"].value, "2.0.0");
    assert.equal(ui["plugin-target-digest"].value, targetDigest);
    await trigger(ui["plugin-upgrade-form"], "submit");
    await trigger(ui["plugin-confirm"]);
    assert.equal(lists, 2);
    assert.match(ui["plugin-inventory-entries"].fullText, /2\.0\.0.*活动版本/);
    assert.match(ui["plugin-inventory-entries"].fullText, /1\.0\.0.*已撤销/);
    revoked = ui["plugin-inventory-entries"].children.find(row => row.fullText.includes("3.0.0"));
    await trigger(revoked.children.at(-1));
    assert.equal(ui["plugin-target-version"].value, "");
    assert.equal(ui["plugin-target-digest"].value, "");
});

test("未配置、旧服务或读取失败时仍可按插件 ID 查询", async () => {
    const cases = [
        [async () => offline, /未配置/],
        [async () => { throw new ApiError(404); }, /不可用/],
        [async () => { throw new ApiError(503, { detail: "C:\\private" }); }, /不可用/],
    ];
    for (const [pluginInventory, message] of cases) {
        const view = workspace({ pluginInventory, async pluginRuntime(id) { assert.equal(id, pluginId); return selection; } });
        await view.trigger(view.ui["manage-plugins"]);
        assert.match(view.ui["plugin-inventory-status"].textContent, message);
        assert.doesNotMatch(view.ui["plugin-inventory-status"].textContent, /private/);
        view.ui["plugin-id"].value = pluginId;
        await view.trigger(view.ui["plugin-lookup"], "submit");
        assert.equal(view.ui["plugin-runtime"].hidden, false);
    }
});

test("关闭或切换连接会中止目录读取，迟到内容与 401 不能更新新连接", async () => {
    const old = Promise.withResolvers();
    let originalSignal;
    const view = workspace({
        async pluginInventory(signal) { originalSignal = signal; return old.promise; },
    });
    await view.trigger(view.ui["manage-plugins"]);
    view.controls.reset();
    assert.equal(originalSignal.aborted, true);
    view.switchConnection({ pluginInventory: async () => offline });
    await view.trigger(view.ui["manage-plugins"]);
    old.reject(new ApiError(401));
    await wait();
    assert.deepEqual(view.unauthorized, []);
    assert.match(view.ui["plugin-inventory-status"].textContent, /未配置/);
});
