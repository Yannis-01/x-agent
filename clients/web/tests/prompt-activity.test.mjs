import assert from "node:assert/strict";
import test from "node:test";
import {
    canAbortPrompt, createPromptActivity, recordAbortAccepted, recordAbortNotAccepted,
    recordPromptSubmitted,
} from "../prompt-activity.mjs";

test("提交后累计 outstanding，abort 受理后逐个减少且不为负", () => {
    const activity = createPromptActivity();
    assert.equal(activity.outstandingCount, 0);
    assert.equal(canAbortPrompt(activity, true), false);
    recordPromptSubmitted(activity);
    recordPromptSubmitted(activity);
    assert.equal(activity.outstandingCount, 2);
    assert.equal(canAbortPrompt(activity, true), true);
    recordAbortAccepted(activity);
    assert.equal(activity.outstandingCount, 1);
    recordAbortAccepted(activity);
    assert.equal(activity.outstandingCount, 0);
    recordAbortAccepted(activity);
    assert.equal(activity.outstandingCount, 0);
    assert.equal(canAbortPrompt(activity, true), false);
});

test("未受理的中止清零，停止中与只读都会禁用停止", () => {
    const activity = createPromptActivity();
    recordPromptSubmitted(activity);
    activity.abortPending = true;
    assert.equal(canAbortPrompt(activity, true), false);
    activity.abortPending = false;
    assert.equal(canAbortPrompt(activity, false), false);
    recordAbortNotAccepted(activity);
    assert.equal(activity.outstandingCount, 0);
});