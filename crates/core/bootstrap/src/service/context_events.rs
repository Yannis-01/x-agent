//! 上下文领域事件到对外通知载荷的转换：把内部事件和会话登记数据整理成 `core-wire` 为对应
//! 事件定义的结构。这里只做字段转换。
//!
//! 事件总线随后还会在 `properties` 里附加路由字段 `directory`。它不在
//! `core-wire` 的定义里，是事件流按目录过滤事件的依据；严格按 `core-wire` 类型解码的
//! 客户端需要先去掉这个字段。
//!
//! 时间一律是 Unix 毫秒，与会话查询接口一致。

use context_management_contracts::session::{Message, MessageBlock, MessageRole};
use serde_json::{Value, json};
use time::OffsetDateTime;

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

/// `message.created` 与 `message.removed` 的 `info`。
///
/// 结构与 SDK 契约里的 `UserMessage` / `AssistantMessage` 一致：`id`、`sessionID`、`role` 直接放在
/// `info` 里。助手消息的 `parentID` 是它所回复的用户消息，客户端据此把回复归到对应的一轮；拿不到
/// 父消息时为 `null`。system 角色没有对应的线上结构，返回 `None`。
pub(crate) fn message_info(
    message: &Message,
    session_id: &str,
    parent_id: Option<&str>,
) -> Option<Value> {
    let role = match message.role {
        MessageRole::System => return None,
        MessageRole::User => "user",
        // 工具结果是模型下一轮回复的输入：SDK 契约把它作为用户消息，客户端据它的 ID 认定后续回复的归属。
        MessageRole::Tool => "user",
        MessageRole::Assistant => "assistant",
    };
    Some(json!({
        "id": message.id.0,
        "sessionID": session_id,
        "role": role,
        "time": { "created": now_ms() },
        "parentID": parent_id,
        "modelID": "",
        "providerID": "",
        "agent": "",
    }))
}

/// `message.updated` 的 `info`：结构是 `{ type, message }`，`message` 带上这条消息的完整内容。
///
/// 客户端先靠 `message.created` 认定回复属于哪一轮，再从这条事件里取到回复正文。system 角色没有
/// 对应的线上结构，返回 `None`。
pub(crate) fn message_body_info(message: &Message) -> Option<Value> {
    let role = match message.role {
        MessageRole::System => return None,
        MessageRole::User => "user",
        MessageRole::Tool => "tool",
        MessageRole::Assistant => "assistant",
    };
    let content: Vec<Value> = message
        .content
        .iter()
        .map(|block| match block {
            MessageBlock::Text(text) => json!({ "type": "text", "text": text }),
            MessageBlock::Thinking(text) => json!({ "type": "thinking", "text": text }),
            MessageBlock::ToolUse { id, name, input } => json!({
                "type": "tool_use",
                "id": id.0,
                "name": name,
                "input": input,
            }),
            MessageBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
            } => json!({
                "type": "tool_result",
                "toolUseID": tool_use_id.0,
                "content": content,
                "isError": is_error,
            }),
            MessageBlock::Image(source) => json!({ "type": "image", "source": source }),
            MessageBlock::Document(source) => json!({ "type": "document", "source": source }),
            MessageBlock::Attachment(value) => json!({ "type": "attachment", "value": value }),
            MessageBlock::Extension(value) => json!({ "type": "extension", "value": value }),
        })
        .collect();
    Some(json!({
        "type": role,
        "message": {
            "id": message.id.0,
            "type": "message",
            "role": role,
            "content": content,
        },
    }))
}
