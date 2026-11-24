// 当前连接或会话内复用未确认的本机写命令标识。
import { ApiError, newCommand } from "./api.mjs";

function retainCommand(error) {
    return !(error instanceof ApiError && !error.retryable && (error.status < 500 || error.explicitlyNonRetryable));
}

export function retainTurnSubmission(error, identity, replaying) {
    if (!(error instanceof ApiError)) return true;
    if (error.status === 409) {
        if (error.code === "session_recovery_required") return false;
        // 只有明确回显原请求的键冲突，才允许相同输入在下次使用新键。
        return !(error.code === "conflict" && error.explicitlyNonRetryable && error.request_id === identity.request_id);
    }
    // 本次重试被拒绝，仍无法排除前一次请求已经提交并丢失回执。
    return replaying || !error.explicitlyNonRetryable;
}

export async function runCommand(commands, values, execute, retain = retainCommand) {
    const key = JSON.stringify(values);
    const stored = commands.get(key);
    if (stored?.promise) return stored.promise;
    const identity = stored?.identity ?? newCommand();
    const entry = { identity };
    commands.set(key, entry);
    entry.promise = Promise.resolve().then(() => execute(identity));
    while (commands.size > 64) {
        const expired = Array.from(commands).find(([, value]) => !value.promise);
        if (!expired) break;
        commands.delete(expired[0]);
    }
    try {
        const response = await entry.promise;
        commands.delete(key);
        return response;
    } catch (error) {
        entry.promise = undefined;
        if (!retain(error, identity, Boolean(stored))) commands.delete(key);
        throw error;
    }
}
