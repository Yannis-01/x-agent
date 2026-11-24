import assert from "node:assert/strict";
import test from "node:test";
import { ApiClient } from "../api.mjs";
import { SessionProjection } from "../events.mjs";

const command = { request_id: "r", idempotency_key: "k" };

test("普通恢复只提交当前 Turn、版本及原命令，并核验回执", async () => {
    let count = 0;
    const api = new ApiClient("test", async (path, options) => {
        assert.equal(path, "/api/v1/turns/turn%2F1/resume");
        assert.equal(options.mode, "same-origin");
        assert.equal(options.headers.get("Authorization"), "Bearer test");
        assert.deepEqual(JSON.parse(options.body), { ...command, state_version: 3 });
        return Response.json({ turn_id: ++count === 1 ? "turn/1" : "foreign", state: "Running", state_version: 5 }, { status: 202 });
    });
    assert.deepEqual(await api.resumeTurn("turn/1", 3, command), { turn_id: "turn/1", state: "Running", state_version: 5 });
    await assert.rejects(api.resumeTurn("turn/1", 3, command), /回执/);
    await assert.rejects(api.resumeTurn("..", 3, command), /无效/);
    assert.equal(count, 2);
});

function setup(active_turns) {
    const projection = new SessionProjection("s");
    projection.restore({ session_id: "s", last_sequence: 0, state: "Active", state_version: 0,
        snapshot_json: JSON.stringify({ active_turns }) });
    return projection;
}

test("暂停流式状态与检查点区分普通恢复、过期审批和对账", () => {
    const normal = { turn_id: "normal", state: "Suspended", state_version: 3, checkpoint_id: null };
    const approved = { turn_id: "hold", state: "Suspended", state_version: 4, checkpoint_id: "sealed" };
    const required = { turn_id: "reconcile", state: "Reconcile", state_version: 2 };
    const projection = setup([normal, approved, required]);
    assert.equal(projection.canResumeTurn("normal"), true);
    assert.equal(projection.canResumeTurn("hold"), false);
    assert.equal(projection.canResumeTurn("reconcile"), false);
    projection.accept({ session_id: "s", turn_id: "normal", sequence: 1, cursor: "s:1", durability: "durable",
        event_type: "TurnApprovalExpired", payload: { state: "Suspended", state_version: 5 } });
    assert.equal(projection.canResumeTurn("normal"), false);
});

test("失败 Turn 只在没有其他活动 Turn 时能恢复，旧版本不能重新放行", () => {
    const projection = setup([{ turn_id: "failed", state: "Failed", state_version: 2 }]);
    assert.equal(projection.canResumeTurn("failed"), true);
    projection.recordTurn({ turn_id: "another", state: "Admitted", state_version: 0 });
    assert.equal(projection.canResumeTurn("failed"), false);
    projection.recordTurn({ turn_id: "another", state: "Completed", state_version: 1 });
    projection.recordTurn({ turn_id: "failed", state: "Running", state_version: 4 });
    projection.recordTurn({ turn_id: "failed", state: "Failed", state_version: 2 });
    assert.equal(projection.canResumeTurn("failed"), false);
});
