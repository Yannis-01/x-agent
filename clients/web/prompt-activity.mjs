// 会话级 prompt 活动状态：排队提交与停止按钮共享同一计数。
// 计数只用于本机提示；服务端 abort 仍按 sessionId 停当前 Run。

export function createPromptActivity() {
    return { outstandingCount: 0, abortPending: false };
}

export function recordPromptSubmitted(activity) {
    activity.outstandingCount += 1;
}

export function recordAbortAccepted(activity) {
    activity.outstandingCount = Math.max(0, activity.outstandingCount - 1);
}

export function recordAbortNotAccepted(activity) {
    activity.outstandingCount = 0;
}

export function canAbortPrompt(activity, writable) {
    return Boolean(writable && !activity.abortPending && activity.outstandingCount > 0);
}