import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import test from "node:test";
import { setImmediate as wait } from "node:timers/promises";
import { ApiClient, ApiError } from "../api.mjs";
import { bindSessionArtifacts } from "../artifacts.mjs";

const content = "<img src=x onerror=alert(1)>\n<script>window.injected=true</script>\n中文";
const artifact = { artifact_id: "a".repeat(64), content_digest: digest(content) };
const second = { artifact_id: "b".repeat(64), content_digest: digest("second") };
const page = (artifacts = [artifact], next_after = null) => ({ artifacts, next_after });
function digest(bytes) { return createHash("sha256").update(bytes).digest("hex"); }

function textResponse(body = content, headers = {}) {
    return new Response(body, { headers: {
        "Content-Type": "text/plain; charset=utf-8",
        "Content-Disposition": `attachment; filename="${artifact.artifact_id}.txt"`,
        ...headers,
    } });
}

test("产物列表和正文以同源授权读取，保留原始文本和下载字节", async () => {
    const seen = [];
    const api = new ApiClient("local-token", async (url, options) => {
        seen.push(url);
        assert.equal(options.method, "GET");
        assert.equal(options.mode, "same-origin");
        assert.equal(options.redirect, "error");
        assert.equal(options.credentials, "omit");
        assert.equal(options.headers.get("Authorization"), "Bearer local-token");
        if (url.endsWith(`/artifacts/${artifact.artifact_id}`)) {
            assert.equal(options.headers.get("Accept"), "text/plain");
            return textResponse();
        }
        return Response.json(page(url.includes("?after=") ? [second] : [artifact]));
    });
    assert.deepEqual(await api.sessionArtifacts("会话/一"), page());
    assert.deepEqual(await api.sessionArtifacts("会话/一", artifact.artifact_id), page([second]));
    const { text, blob } = await api.sessionArtifact("会话/一", artifact);
    assert.equal(text, content);
    assert.equal(await blob.text(), content);
    assert.deepEqual(seen, [
        "/api/v1/sessions/%E4%BC%9A%E8%AF%9D%2F%E4%B8%80/artifacts",
        `/api/v1/sessions/%E4%BC%9A%E8%AF%9D%2F%E4%B8%80/artifacts?after=${artifact.artifact_id}`,
        `/api/v1/sessions/%E4%BC%9A%E8%AF%9D%2F%E4%B8%80/artifacts/${artifact.artifact_id}`,
    ]);
});

test("拒绝脏路径、错误分页、伪装 MIME、长度溢出、无效 UTF-8 和摘要冲突", async () => {
    let calls = 0;
    const rejecting = new ApiClient("local-token", async () => { calls++; throw Error("unexpected fetch"); });
    await assert.rejects(rejecting.sessionArtifacts(".."));
    await assert.rejects(rejecting.sessionArtifacts("s", "../outside"));
    await assert.rejects(rejecting.sessionArtifacts("s", `${artifact.artifact_id}\n`));
    await assert.rejects(rejecting.sessionArtifact("s", { ...artifact, artifact_id: "https://outside.invalid" }));
    assert.equal(calls, 0);
    for (const invalid of [page([artifact, artifact]), page([second, artifact]), page([artifact], second.artifact_id),
        page([{ ...artifact, content_digest: "x" }]), page(Array.from({ length: 51 }, (_, i) => ({
            ...artifact, artifact_id: i.toString(16).padStart(64, "0"),
        })))]) {
        const api = new ApiClient("local-token", async () => Response.json(invalid));
        await assert.rejects(api.sessionArtifacts("s"), /无效|游标/);
    }
    const invalidUtf8 = Uint8Array.from([0xc0, 0xaf]);
    for (const [response, entry, expected] of [
        [textResponse(content, { "Content-Type": "text/html" }), artifact, /格式/],
        [textResponse(content, { "Content-Disposition": "attachment; filename=foo.html" }), artifact, /格式/],
        [textResponse(content, { "Content-Length": "99999999" }), artifact, /长度/],
        [textResponse("x".repeat(16 * 1024 + 1)), artifact, /长度/],
        [textResponse(invalidUtf8), { ...artifact, content_digest: digest(invalidUtf8) }, /UTF-8/],
        [textResponse("different"), artifact, /摘要/],
    ]) {
        const api = new ApiClient("local-token", async () => response);
        await assert.rejects(api.sessionArtifact("s", entry), expected);
    }
});

class Element extends EventTarget {
    children = [];
    hidden = false;
    disabled = false;
    textContent = "";
    constructor(ownerDocument) { super(); this.ownerDocument = ownerDocument; }
    append(...nodes) { this.children.push(...nodes); }
    replaceChildren(...nodes) { this.children = nodes; }
    click() { this.dispatchEvent(new Event("click")); }
    remove() {}
    set innerHTML(_) { assert.fail("托管产物禁止经 HTML 解析"); }
}

function workspace(api) {
    const downloads = [];
    const ownerDocument = { createElement(tag) {
        const element = new Element(ownerDocument);
        if (tag === "a") element.click = () => downloads.push({ url: element.href, name: element.download,
            download: fetch(element.href).then(response => response.text()) });
        return element;
    } };
    const elements = new Map();
    const ui = new Proxy({}, { get(_, id) {
        if (!elements.has(id)) elements.set(id, new Element(ownerDocument));
        return elements.get(id);
    } });
    const connection = { api, sessionArtifacts: true, readOnly: false };
    const selection = id => ({ connection, projection: { sessionId: id, snapshot: {} } });
    let current = selection("first");
    const unauthorized = [];
    const controls = bindSessionArtifacts(ui, { getSelection: () => current, onUnauthorized: error => unauthorized.push(error) });
    const select = id => { current = id ? selection(id) : undefined; return controls.observe(current); };
    const click = async element => { element.click(); await wait(); };
    const preview = () => click(ui["artifact-list"].children[0].children.at(-1));
    return { ui, connection, controls, downloads, unauthorized, select, click, preview };
}

test("危险文本只显示为文字，明确下载使用固定文本文件名并释放 Blob URL", async () => {
    const view = workspace({
        sessionArtifacts: async () => page(),
        sessionArtifact: async () => ({ text: content, blob: new Blob([content]) }),
    });
    await view.select("readable");
    await view.preview();
    assert.equal(view.ui["artifact-preview-text"].textContent, content);
    assert.equal(view.ui["artifact-preview-text"].children.length, 0);
    assert.equal(view.ui["artifact-preview-digest"].textContent, artifact.content_digest);
    await view.click(view.ui["artifact-save"]);
    assert.equal(view.downloads.length, 1);
    const item = view.downloads[0];
    assert.equal(item.name, `${artifact.artifact_id}.txt`);
    assert.equal(await item.download, content);
    view.controls.clear();
    await assert.rejects(fetch(item.url));
    assert.equal(view.ui["artifact-preview-text"].textContent, "");
    assert.equal(view.ui["artifact-preview-digest"].textContent, "");
});

test("切换会话和维护状态复位，跨会话的迟到预览不会显示或下载", async () => {
    const deferred = Promise.withResolvers();
    let oldSignal;
    const view = workspace({
        sessionArtifacts: async id => page(id === "first" ? [artifact] : [second]),
        sessionArtifact: async (id, entry, signal) => {
            if (id !== "first") return { text: "second", blob: new Blob(["second"]) };
            oldSignal = signal;
            return deferred.promise;
        },
    });
    await view.select("first");
    await view.preview();
    assert.ok(oldSignal);
    await view.select("second");
    assert.equal(oldSignal.aborted, true);
    await view.preview();
    deferred.resolve({ text: content, blob: new Blob([content]) });
    await wait();
    assert.equal(view.ui["artifact-preview-text"].textContent, "second");
    view.connection.readOnly = true;
    await view.select("second");
    assert.equal(view.ui["session-artifacts"].hidden, true);
    assert.equal(view.ui["artifact-preview-text"].textContent, "");
    await view.click(view.ui["artifact-save"]);
    assert.deepEqual(view.downloads, []);
    view.connection.readOnly = false;
    view.connection.sessionArtifacts = false;
    await view.select("legacy");
    assert.equal(view.ui["session-artifacts"].hidden, true);
});

test("正文无法读取时隐藏下载，401 交给工作台注销", async () => {
    let status = 404;
    const view = workspace({
        sessionArtifacts: async () => page(),
        sessionArtifact: async () => { throw new ApiError(status, { detail: "不要显示的服务端路径" }); },
    });
    await view.select("active");
    await view.preview();
    assert.equal(view.ui["artifact-save"].hidden, true);
    assert.match(view.ui["artifact-preview-status"].textContent, /不可用|已移除/);
    assert.doesNotMatch(view.ui["artifact-preview-status"].textContent, /服务端路径/);
    status = 401;
    await view.preview();
    assert.equal(view.unauthorized[0].status, 401);
});

test("分页严格用上一页末项，注销清掉等待中的列表读取", async () => {
    const full = Array.from({ length: 50 }, (_, index) => ({
        ...artifact, artifact_id: index.toString(16).padStart(64, "0"),
    }));
    const boundary = full.at(-1).artifact_id;
    const calls = [];
    const deferred = Promise.withResolvers();
    const view = workspace({
        sessionArtifacts: async (session, after, signal) => {
            calls.push({ session, after, signal });
            if (calls.length === 4) return deferred.promise;
            return after ? page([second]) : page(full, boundary);
        },
    });
    await view.select("active");
    assert.equal(view.ui["artifact-list"].children.length, 50);
    await view.click(view.ui["artifact-next"]);
    assert.equal(view.ui["artifact-list"].children.length, 1);
    assert.equal(view.ui["artifact-next"].disabled, true);
    await view.click(view.ui["artifact-previous"]);
    assert.equal(view.ui["artifact-list"].children.length, 50);
    assert.deepEqual(calls.map(call => call.after), [undefined, boundary, undefined]);
    await view.click(view.ui["artifact-refresh"]);
    assert.ok(calls[3]);
    view.connection.loggingOut = true;
    await view.select("active");
    assert.equal(calls[3].signal.aborted, true);
    deferred.resolve(page());
    await wait();
    assert.equal(view.ui["session-artifacts"].hidden, true);
    assert.equal(view.ui["artifact-list"].children.length, 0);
});
