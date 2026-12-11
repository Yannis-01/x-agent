//! prompt/agent 型 hook 的条件门出参映射：对齐旧 CodeAgent 的 `{ok, reason}` 语义。
use serde_json::{Value, json};

/// 把模型/子代理文本解析为条件门回答；非 JSON 文本或缺 ok 字段按条件满足处理。
pub(super) fn answer(text: &str) -> Value {
    match serde_json::from_str::<Value>(text.trim()) {
        Ok(value) if value.get("ok").and_then(Value::as_bool).is_some() => value,
        _ => json!({ "ok": true, "content": text }),
    }
}

/// ok=false 映射为标准阻断出参：Stop/SubagentStop 阻断停止（继续循环），
/// 其余事件阻断工具并请求停续跑（stop_loop 由运行时消费）。
pub(super) fn output(hook_name: &str, answer: Value) -> Value {
    if answer.get("ok").and_then(Value::as_bool) != Some(false) {
        return answer;
    }
    let reason = answer
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or("hook condition not met");
    if matches!(hook_name, "Stop" | "SubagentStop") {
        json!({ "decision": "block", "reason": reason })
    } else {
        json!({
            "decision": "block",
            "reason": reason,
            "continue": false,
            "stopReason": reason,
        })
    }
}

#[cfg(test)]
#[path = "../../tests/unit/plugin/gate.rs"]
mod tests;
