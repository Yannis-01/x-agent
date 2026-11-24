import assert from "node:assert/strict";
import test from "node:test";
import { ApiClient } from "../api.mjs";
import { SessionBranches } from "../branches.mjs";
import { bindSessionCatalog, validateSessionPage } from "../session-catalog.mjs";

function entry(id) {
    return { session_id: id, workspace_id: "local", title: null, state: "Active", state_version: 0,
        updated_at: "2026-11-22 18:00:00" };
}

test("会话目录沿 SQLite UTF-8 顺序分页，并将游标编码到同源 GET", async () => {
    const api = new ApiClient("local", async (path, options) => {
        assert.equal(path, "/api/v1/sessions?limit=2&after=prior%2Fkey");
        assert.equal(options.method, "GET");
        assert.equal(options.headers.get("Authorization"), "Bearer local");
        return Response.json({ sessions: [entry("\uE000"), entry("\u{10000}")], next_after: "\u{10000}" });
    });
    assert.equal((await api.sessionCatalog("prior/key", 2)).next_after, "\u{10000}");
    for (const page of [
        { sessions: [entry("old"), entry("old")], next_after: "old" },
        { sessions: [entry("first")], next_after: "first" },
        { sessions: [entry("older")], next_after: null },
        { sessions: [entry("z")] },
    ]) assert.throws(() => validateSessionPage(page, "prior/key", 2), /目录/);
});

test("会话目录按条目读取保留截止时间，并兼容旧服务省略该字段", () => {
    const retention = "2031-02-03T01:04:05.006Z";
    const sessions = [entry("a"), { ...entry("b"), retention_until: retention }];
    const page = validateSessionPage({ sessions, next_after: null }, null, 2);
    assert.equal(page.sessions[0].retention_until, undefined);
    assert.equal(page.sessions[1].retention_until, retention);
    for (const invalid of [null, 10, "2031-02-30T01:04:05Z", "2031-02-03T01:04:05Z\n"]) {
        assert.throws(() => validateSessionPage({ sessions: [{ ...entry("a"), retention_until: invalid }],
            next_after: null }, null, 2), /目录/);
    }
});

class CatalogElement extends EventTarget {
    children = [];
    ownerDocument = { createElement: name => new CatalogElement(name) };
    constructor(name) { super(); this.name = name; }
    append(...nodes) { this.children.push(...nodes); }
    replaceChildren(...nodes) { this.children = nodes; }
}

test("会话目录只在有截止时间的条目显示时间，点击仍打开原会话", async () => {
    const retention = "2031-02-03T01:04:05.006Z";
    const sessions = [entry("a"), { ...entry("b"), retention_until: retention }];
    const ids = ["session-catalog", "catalog-entries", "catalog-previous", "catalog-next", "catalog-refresh", "catalog-status"];
    const ui = Object.fromEntries(ids.map(id => [id, new CatalogElement(id)]));
    const connection = { api: { sessionCatalog: async () => validateSessionPage({ sessions, next_after: null }, null, 2) } };
    const opened = [];
    const catalog = bindSessionCatalog(ui, { getConnection: () => connection, getSelection: () => null,
        openSession: id => opened.push(id), onUnauthorized: assert.fail });
    catalog.start(connection, true);
    await Promise.resolve();
    const [oldRow, currentRow] = ui["catalog-entries"].children;
    assert.equal(oldRow.children.length, 1);
    const [button, caption] = currentRow.children;
    const [label, timestamp] = caption.children;
    assert.match(label, /保留截止/);
    assert.equal(timestamp.name, "time");
    assert.equal(timestamp.dateTime, retention);
    button.dispatchEvent(new Event("click"));
    assert.deepEqual(opened, ["b"]);
});

function snapshot(sequence, branches) {
    return { session_id: "a", branch_catalog: { last_sequence: sequence, branches } };
}

function branch(branch_id, parent_branch_id = null, latest_fork_event_id = "genesis") {
    return { branch_id, parent_branch_id, latest_fork_event_id };
}

test("分支只按同一会话的当前快照和递增事实推进，不受旧快照回退", () => {
    const branches = new SessionBranches("a");
    branches.restore(snapshot(5, [branch("branch-a", null, "latest-a"), branch("experiment", "branch-a")]));
    assert.equal(branches.select("experiment"), true);
    assert.equal(branches.select("foreign"), false);
    assert.equal(branches.selected.branch_id, "experiment");
    assert.equal(branches.restore(snapshot(3, [branch("branch-a", null, "old-a")])), false);
    assert.equal(branches.selected.branch_id, "experiment");
    assert.equal(branches.records.get("branch-a").latest_fork_event_id, "latest-a");
    assert.throws(() => branches.restore({ ...snapshot(9, [branch("foreign")]), session_id: "b" }), /会话/);
    assert.throws(() => branches.restore(snapshot(6, [branch("branch-a"), branch("cross", "missing")])), /分支/);
});

test("分支创建采用精确三元组，Turn 只提交同一 Session 的分支", async () => {
    const seen = [];
    const api = new ApiClient("local", async (path, options) => {
        seen.push([path, JSON.parse(options.body)]);
        if (path.endsWith("/branches")) return Response.json({ session_id: "a", branch_id: "test" }, { status: 201 });
        return Response.json({ turn_id: "t", state: "Admitted", state_version: 0 }, { status: 202 });
    });
    const command = { branch_id: "test", parent_branch_id: "branch-a", fork_event_id: "cut" };
    const selected = await api.createBranch("a", command);
    const turn = { request_id: "r", idempotency_key: "k" };
    await api.submitTurn("a", "hello", turn, undefined, selected);
    await assert.rejects(api.submitTurn("b", "hello", turn, undefined, selected), /会话/);
    assert.deepEqual(seen, [["/api/v1/sessions/a/branches", command],
        ["/api/v1/sessions/a/turns", { ...turn, input: "hello", client_capabilities: ["sse"], branch_id: "test" }]]);
    const invalid = new ApiClient("local", async () => Response.json({ session_id: "b", branch_id: "test" }, { status: 201 }));
    await assert.rejects(invalid.createBranch("a", command), /回执/);
});
