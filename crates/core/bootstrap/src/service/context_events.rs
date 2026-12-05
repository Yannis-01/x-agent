//! 上下文领域事件到对外通知载荷的转换：把内部事件和会话登记数据整理成 `core-wire` 为对应
//! 事件定义的结构。这里只做字段转换。
//!
//! 事件总线随后还会在 `properties` 里附加路由字段 `directory` 与 `ownerID`。它们不在
//! `core-wire` 的定义里，是事件流按所有者和目录过滤事件的依据；严格按 `core-wire` 类型解码的
//! 客户端需要先去掉这两个字段。
//!
//! 时间一律是 Unix 毫秒，与会话查询接口一致。

use context_management_contracts::session::{Message, MessageBlock, MessageRole};
use serde_json::{Value, json};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

/// 没有任何标题来源时的会话标题，与会话查询的标题回退链终点一致。
pub(crate) const DEFAULT_TITLE: &str = "(session)";

/// 没有多项目概念时的项目标识，与会话查询返回的 `projectID` 一致。
const PROJECT_ID: &str = "default";

/// 组装会话信息所需的登记数据。
pub(crate) struct SessionFacts {
    /// 会话的工作目录。
    pub(crate) directory: String,
    /// 创建时刻，Unix 毫秒。
    pub(crate) created_at: f64,
    /// 最近一次更新的时刻，Unix 毫秒。
    pub(crate) updated_at: f64,
}

/// 把 Unix 秒换成对外使用的毫秒。
fn unix_ms(seconds: f64) -> f64 {
    seconds * 1000.0
}

/// 当前时刻，Unix 毫秒。
pub(crate) fn now_ms() -> f64 {
    let now = OffsetDateTime::now_utc();
    unix_ms(now.unix_timestamp() as f64) + f64::from(now.nanosecond()) / 1e6
}

/// `session.created` 与 `session.updated` 的 `info`：`core-wire` 定义的会话结构。
///
/// `title` 是事件的发布方解析好的显示标题。`core-wire` 要求必填、而会话没有对应数据的字段取
///固定值：`slug` 使用会话 ID，`version` 是本程序的版本号。
pub(crate) fn session_info(session_id: &str, facts: &SessionFacts, title: &str) -> Value {
    json!({
        "id": session_id,
        "slug": session_id,
        "projectID": PROJECT_ID,
        "directory": facts.directory,
        "title": title,
        "version": env!("CARGO_PKG_VERSION"),
        "time": {
            "created": facts.created_at,
            "updated": facts.updated_at,
        },
    })
}

/// `message.created` 与 `message.removed` 的 `info`：`core-wire` 定义的用户或助手消息头。
///
/// 正文由随后的 `message.part.*` 事件携带，这里只放消息身份、时间和角色。system 角色没有
/// 对应的线上结构，返回 `None`。
pub(crate) fn message_info(session_id: &str, message: &Message) -> Option<Value> {
    let created = OffsetDateTime::parse(&message.timestamp, &Rfc3339)
        .map(|time| unix_ms(time.unix_timestamp() as f64) + f64::from(time.nanosecond()) / 1e6_f64)
        .unwrap_or_default();
    let role = match message.role {
        MessageRole::System => return None,
        MessageRole::Assistant => "assistant",
        MessageRole::User => "user",
        // 工具结果只通过 `message.part.*` 的 tool part 对外；消息头没有 tool 角色，
        // 不能把它降级成 user 后发出。
        MessageRole::Tool => return None,
    };
    let mut info = json!({
        "id": message.id.0,
        "sessionID": session_id,
        "role": role,
        "time": { "created": created },
    });
    if role == "user" {
        // 用户消息的模型、接入方与代理标识在当前消息模型中没有来源，按契约要求给空串。
        info["modelID"] = json!("");
        info["providerID"] = json!("");
        info["agent"] = json!("");
    } else {
        if let Some(model) = &message.model_response_id {
            info["modelID"] = json!(model);
        }
        if let Some(usage) = message.usage {
            info["tokens"] = json!({
                "input": usage.input_tokens,
                "output": usage.output_tokens,
                "cacheWrite": usage.cache_creation_input_tokens,
                "cacheRead": usage.cache_read_input_tokens,
            });
        }
        if message.is_api_error {
            info["error"] = json!({ "message": message_text(message) });
            info["finish"] = json!("error");
        } else if let Some(reason) = message.stop_reason.as_deref() {
            info["finish"] = json!(match reason {
                "end_turn" => "completed",
                "tool_use" => "tool-calls-pending",
                // 契约没有 max_tokens 等更细的终态；保留为 unknown，避免误报 completed。
                _ => "unknown",
            });
        }
    }
    if message
        .meta
        .get("isCompactSummary")
        .and_then(Value::as_bool)
        == Some(true)
    {
        info["isCompactSummary"] = json!(true);
    }
    Some(info)
}

fn message_text(message: &Message) -> String {
    message
        .content
        .iter()
        .filter_map(|block| match block {
            MessageBlock::Text(text) | MessageBlock::Thinking(text) => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}
