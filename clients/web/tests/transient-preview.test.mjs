import assert from "node:assert/strict";
import test from "node:test";
import { ApiError } from "../api.mjs";
import { followSession, SessionProjection } from "../events.mjs";

const token = (sequence, text, extra = {}) => ({
    session_id: "session", turn_id: "turn", event_type: "Token", durability: "transient",
    stream_sequence: sequence, payload: { text, token_index: sequence, turn_state_version: 1 }, ...extra,
});

test("Token 形成临时草稿，持久完成替换草稿并独立推进游标", () => {
    const view = new SessionProjection("session");
    assert.equal(view.accept(token(1, "你好")), true);
    assert.equal(view.accept(token(2, " 🌱")), true);
    assert.equal(view.accept(token(2, "重复")), false);
    assert.equal(view.liveDrafts.get("turn").text, "你好 🌱");
    assert.equal(view.cursor, undefined);
    assert.equal(view.events.length, 0);
    assert.equal(view.accept({
        session_id: "session", turn_id: "turn", event_type: "TurnCompleted", durability: "durable",
        sequence: 1, cursor: "session:1",
        payload: { state: "Completed", state_version: 2, output_message_id: "answer" },
    }), true);
    assert.equal(view.liveDrafts.size, 0);
    assert.equal(view.outputs.get("answer"), "turn");
    assert.equal(view.accept(token(3, "迟到")), false);
    assert.equal(view.cursor, "session:1");
});

test("断线后清空临时预览和连接序号，拒绝携带持久游标的信号", () => {
    const view = new SessionProjection("session");
    assert.equal(view.accept(token(1, "伪造", { cursor: "session:10" })), false);
    assert.equal(view.accept(token(8, "旧连接")), true);
    assert.equal(view.clearLive(), true);
    assert.equal(view.accept(token(1, "新连接")), true);
    assert.equal(view.liveDrafts.get("turn").text, "新连接");
    assert.equal(view.cursor, undefined);
});

test("工具进度只呈现受支持的阶段和操作", () => {
    const view = new SessionProjection("session");
    const signal = (phase, operation) => token(1, "", {
        event_type: "ToolProgress", payload: { phase, operation, text: "工具参数正文" },
    });
    assert.equal(view.accept(signal("arbitrary", "save_artifact")), false);
    assert.equal(view.accept(signal("started", "arbitrary")), false);
    assert.equal(view.accept(signal("started", "save_artifact")), true);
    assert.deepEqual(view.liveDrafts.get("turn"), { text: "", progress: "保存产物 · 执行中" });
    assert.equal(view.cursor, undefined);
});

test("等待审批的持久状态清空旧执行预览", () => {
    const view = new SessionProjection("session");
    assert.equal(view.accept(token(1, "审批前草稿")), true);
    assert.equal(view.accept({
        session_id: "session", turn_id: "turn", event_type: "TurnWaitingApproval", durability: "durable",
        sequence: 1, cursor: "session:1",
        payload: { state: "WaitingApproval", state_version: 2 },
    }), true);
    assert.equal(view.liveDrafts.size, 0);
    assert.equal(view.accept(token(2, "上一轮迟到 Token")), false);
});

test("预览丢片后只展示连续后缀，旧执行版本不能追加", () => {
    const view = new SessionProjection("session");
    view.recordTurn({ turn_id: "turn", state: "Running", state_version: 3 });
    const segment = (seq, index, version, text) => token(seq, text, {
        payload: { text, token_index: index, turn_state_version: version },
    });
    assert.equal(view.accept(segment(1, 1, 1, "旧执行")), false);
    assert.equal(view.accept(segment(2, 1, 3, "当前前缀")), true);
    assert.equal(view.accept(segment(3, 3, 3, "保留后缀")), true);
    assert.equal(view.liveDrafts.get("turn").text, "保留后缀");
    assert.equal(view.liveDrafts.get("turn").incomplete, true);
    assert.equal(view.accept(segment(4, 4, 3, "。")), true);
    assert.equal(view.liveDrafts.get("turn").text, "保留后缀。");
});

test("鉴权终止订阅时清空预览并通知视图", async () => {
    const view = new SessionProjection("session");
    view.accept(token(1, "临时预览"));
    let updates = 0;
    await assert.rejects(followSession({
        snapshot: async () => { throw new ApiError(403, { code: "permission_denied" }); },
    }, view, { updatePreview: () => updates++ }), { status: 403 });
    assert.equal(view.liveDrafts.size, 0);
    assert.equal(updates, 1);
});
