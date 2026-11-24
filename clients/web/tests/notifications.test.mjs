import assert from "node:assert/strict";
import test from "node:test";
import { ApiClient, ApiError } from "../api.mjs";
import { bindNotificationInbox } from "../notifications.mjs";

const notice = {
    notification_id: "notice-1", event_id: "event-1", session_id: "session-1", turn_id: null,
    category: "approval", state: "pending", occurred_at: "2026-11-23T00:00:00Z",
    resource_version: 7, severity: "high", title: "等待审批", suggested_action: "查看待审批事项",
};

test("通知读取和确认证明使用同源凭据及原资源版本", async () => {
    const calls = [];
    const api = await ApiClient.redeem("local-device", "c".repeat(64), undefined, async (url, options) => {
        if (url === "/api/v1/auth/browser/redeem") {
            return Response.json({ token: "a".repeat(64), csrf_token: "b".repeat(64), expires_at: 4_102_444_800 });
        }
        calls.push([url, options]);
        if (options.method === "GET") return Response.json({ notifications: [notice], next_after: null });
        const { event_id, resource_version, notification_id } = notice;
        return Response.json({ notification_id, event_id, resource_version, state: "acknowledged",
            acknowledged_at: "2026-11-23T00:01:00Z" });
    });
    const page = await api.notificationList("n + next", new AbortController().signal);
    assert.deepEqual(page.notifications, [notice]);
    const input = { request_id: "req", idempotency_key: "key" };
    const receipt = await api.acknowledgeNotification(notice, input);
    assert.equal(receipt.state, "acknowledged");
    assert.equal(calls[0][0], "/api/v1/notifications?limit=50&after=n+%2B+next");
    assert.equal(calls[1][0], "/api/v1/notifications/notice-1/acknowledge");
    assert.equal(calls[1][1].mode, "same-origin");
    assert.equal(calls[1][1].headers.get("X-CodeAgent-CSRF"), "b".repeat(64));
    assert.deepEqual(JSON.parse(calls[1][1].body), { ...input, event_id: "event-1", resource_version: 7 });
});

class Control extends EventTarget {
    children = [];
    hidden = true;
    open = false;
    dataset = {};
    ownerDocument = { createElement: () => new Control() };
    append(...nodes) { this.children.push(...nodes); }
    replaceChildren(...nodes) { this.children = nodes; }
    close() { this.open = false; }
    showModal() { this.open = true; }
}

test("通知只能导航至当前打开页面中的有效会话绑定", async context => {
    const approval = { ...notice, turn_id: "turn-1" };
    const maintenance = { ...notice, notification_id: "notice-2", event_id: "event-2",
        session_id: null, category: "maintenance" };
    let items = [approval, maintenance];
    const current = { readOnly: true, abort: new AbortController(), api: {
        async notificationList() { return { notifications: items, next_after: null }; },
    } };
    let connection = current;
    const controls = new Map();
    const ui = new Proxy({}, { get(_, id) {
        if (!controls.has(id)) controls.set(id, new Control());
        return controls.get(id);
    } });
    const navigation = [];
    const inbox = bindNotificationInbox(ui, { getConnection: () => connection,
        submitCommand: assert.fail, onUnauthorized: assert.fail,
        openSession: (...args) => navigation.push(args),
    });
    context.after(() => inbox.stop());
    await inbox.start(current);
    ui["notifications-show"].dispatchEvent(new Event("click"));
    const [approvalRow, noticeRow] = ui["notifications-list"].children;
    assert.equal(noticeRow.children.some(child => child.textContent?.startsWith("前往")), false);
    const old = approvalRow.children.find(child => child.textContent === "前往审批");
    assert.ok(old);
    await new Promise(resolve => setImmediate(resolve));
    items = [{ ...approval, resource_version: 8 }, maintenance];
    ui["notifications-refresh"].dispatchEvent(new Event("click"));
    await new Promise(resolve => setImmediate(resolve));
    old.dispatchEvent(new Event("click"));
    assert.equal(navigation.length, 0);
    const latest = ui["notifications-list"].children[0].children.at(-2);
    connection = { ...current };
    latest.dispatchEvent(new Event("click"));
    assert.equal(navigation.length, 0);
    connection = current;
    latest.dispatchEvent(new Event("click"));
    assert.equal(ui["notifications-dialog"].open, false);
    assert.deepEqual(navigation, [["session-1", { turnId: "turn-1", preferApproval: true }]]);
    latest.dispatchEvent(new Event("click"));
    assert.equal(navigation.length, 1);
});

test("收件箱按事件去重，确认回执只移除本事件并刷新当前连接", async context => {
    let notices = [notice, { ...notice, notification_id: "duplicate" }];
    const mutations = [];
    const current = { api: {
        async notificationList() { return { notifications: notices, next_after: null }; },
        async acknowledgeNotification(item, data) {
            mutations.push([item, data]);
            notices = [];
            return { notification_id: item.notification_id };
        },
    }, abort: new AbortController() };
    const controls = new Map();
    const ui = new Proxy({}, { get(_, id) {
        if (!controls.has(id)) controls.set(id, new Control());
        return controls.get(id);
    } });
    const binding = bindNotificationInbox(ui, { getConnection: () => current,
        submitCommand: async (connection, key, execute) => {
            assert.equal(connection, current);
            assert.deepEqual(key, ["notification", "notice-1", "event-1", 8]);
            return execute({ request_id: "ack-r", idempotency_key: "ack-k" });
        }, onUnauthorized: error => assert.fail(error),
    });
    context.after(() => binding.stop());
    await binding.start(current);
    ui["notifications-show"].dispatchEvent(new Event("click"));
    assert.equal(ui["notifications-dialog"].open, true);
    assert.equal(ui["notifications-list"].children.length, 1);
    const oldButton = ui["notifications-list"].children[0].children.at(-1);
    await new Promise(resolve => setImmediate(resolve));
    notices = [{ ...notice, resource_version: 8 }];
    ui["notifications-refresh"].dispatchEvent(new Event("click"));
    await new Promise(resolve => setImmediate(resolve));
    oldButton.dispatchEvent(new Event("click"));
    assert.equal(mutations.length, 0);
    ui["notifications-list"].children[0].children.at(-1).dispatchEvent(new Event("click"));
    await new Promise(resolve => setImmediate(resolve));
    assert.equal(mutations.length, 1);
    assert.equal(mutations[0][0].event_id, "event-1");
    assert.equal(mutations[0][0].resource_version, 8);
    assert.match(ui["notifications-state"].textContent, /没有待确认/);
    binding.stop();
    assert.equal(ui["notifications-dialog"].open, false);
});

for (const status of [404, 409]) {
    test(`确认返回 ${status} 时移除旧版本，重新读取后才可确认`, async context => {
        const current = { abort: new AbortController() };
        let reads = 0;
        let updates = 0;
        let reload;
        current.api = {
            async notificationList() {
                reads++;
                if (updates) return new Promise(resolve => { reload = resolve; });
                return { notifications: [notice], next_after: null };
            },
            async acknowledgeNotification() {
                updates++;
                throw new ApiError(status);
            },
        };
        const controls = new Map();
        const ui = new Proxy({}, { get(_, id) {
            if (!controls.has(id)) controls.set(id, new Control());
            return controls.get(id);
        } });
        const inbox = bindNotificationInbox(ui, { getConnection: () => current,
            submitCommand: (_, _key, execute) => execute({ request_id: "r", idempotency_key: "k" }),
            onUnauthorized: assert.fail,
        });
        context.after(() => inbox.stop());
        await inbox.start(current);
        const old = ui["notifications-list"].children[0].children.at(-1);
        const previous = reads;
        old.dispatchEvent(new Event("click"));
        await new Promise(resolve => setImmediate(resolve));
        assert.equal(updates, 1);
        assert.equal(ui["notifications-list"].children.length, 0);
        assert.equal(reads, previous + 1);
        old.dispatchEvent(new Event("click"));
        assert.equal(updates, 1);
        reload({ notifications: [{ ...notice, resource_version: 8 }], next_after: null });
        await new Promise(resolve => setImmediate(resolve));
        assert.equal(ui["notifications-list"].children.length, 1);
    });
}

test("确认后的新读取不会被确认前失效的读取覆盖", async context => {
    let reads = 0;
    let finishOld;
    let authErrors = 0;
    const current = { abort: new AbortController(), api: {
        async notificationList() {
            reads++;
            if (reads === 2) return new Promise((_, reject) => { finishOld = reject; });
            return { notifications: reads === 1 ? [notice] : [], next_after: null };
        },
        async acknowledgeNotification() { throw new ApiError(409); },
    } };
    const controls = new Map();
    const ui = new Proxy({}, { get(_, id) {
        if (!controls.has(id)) controls.set(id, new Control());
        return controls.get(id);
    } });
    const inbox = bindNotificationInbox(ui, { getConnection: () => current,
        submitCommand: (_, _key, execute) => execute({ request_id: "r", idempotency_key: "k" }),
        onUnauthorized: () => { authErrors++; },
    });
    context.after(() => inbox.stop());
    await inbox.start(current);
    ui["notifications-refresh"].dispatchEvent(new Event("click"));
    const old = ui["notifications-list"].children[0].children.at(-1);
    old.dispatchEvent(new Event("click"));
    await new Promise(resolve => setImmediate(resolve));
    assert.equal(reads, 3);
    finishOld(new ApiError(401));
    await new Promise(resolve => setImmediate(resolve));
    assert.equal(authErrors, 0);
    assert.equal(ui["notifications-list"].children.length, 0);
});
