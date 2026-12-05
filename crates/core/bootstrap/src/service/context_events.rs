//! 上下文领域事件到对外通知载荷的转换：把内部事件和会话登记数据整理成 `core-wire` 为对应
//! 事件定义的结构。这里只做字段转换。
//!
//! 事件总线随后还会在 `properties` 里附加路由字段 `directory` 与 `ownerID`。它们不在
//! `core-wire` 的定义里，是事件流按所有者和目录过滤事件的依据；严格按 `core-wire` 类型解码的
//! 客户端需要先去掉这两个字段。
//!
//! 时间一律是 Unix 毫秒，与会话查询接口一致。存储层登记的时刻是 Unix 秒，在这里换算。

use codeagent_plugin_session_management::storage::SessionRecord;
use context_management_contracts::session::{Message, MessageBlock, MessageRole};
use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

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

impl SessionFacts {
    /// 取自存储层登记信息的数据。
    pub(crate) fn from_record(record: SessionRecord) -> Self {
        Self {
            directory: record.directory,
            created_at: unix_ms(record.created_at),
            updated_at: unix_ms(record.updated_at),
        }
    }
}

/// 存储层登记的时刻是 Unix 秒，对外使用毫秒。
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

/// `message.created` 与 `message.removed` 的 `info`：按角色转换成 `core-wire` 的消息结构。
///
/// `core-wire` 只有 user 与 assistant 两种消息。工具结果在转录里本来就按 user 消息保存，这里
/// 同样归入 user；system 角色没有对应的线上结构，返回 `None`。user 消息必填的模型、接入方和
/// 代理标识没有数据来源，留空。
pub(crate) fn message_info(message: &Message, session_id: &str) -> Option<Value> {
    let created = OffsetDateTime::parse(&message.timestamp, &Rfc3339)
        .map(|time| unix_ms(time.unix_timestamp() as f64) + f64::from(time.nanosecond()) / 1e6)
        .unwrap_or_default();
    match message.role {
        MessageRole::System => None,
        MessageRole::User | MessageRole::Tool => Some(json!({
            "id": message.id.0,
            "sessionID": session_id,
            "role": "user",
            "time": { "created": created },
            "modelID": "",
            "providerID": "",
            "agent": "",
        })),
        MessageRole::Assistant => {
            let mut info = json!({
                "id": message.id.0,
                "sessionID": session_id,
                "role": "assistant",
                "time": { "created": created },
            });
            if let Some(usage) = message.usage {
                info["tokens"] = json!({
                    "input": usage.input_tokens,
                    "output": usage.output_tokens,
                    "cacheWrite": usage.cache_creation_input_tokens,
                    "cacheRead": usage.cache_read_input_tokens,
                });
            }
            if message.is_api_error {
                info["error"] = json!({ "message": text_of(message) });
            }
            if let Some(finish) = finish_of(message) {
                info["finish"] = json!(finish);
            }
            Some(info)
        }
    }
}

/// 消息里各文本块的内容，用换行连接。
fn text_of(message: &Message) -> String {
    message
        .content
        .iter()
        .filter_map(|block| match block {
            MessageBlock::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `core-wire` 的结束原因：API 出错为 `error`，其余按停止原因归类，无法识别的为 `unknown`。
fn finish_of(message: &Message) -> Option<&'static str> {
    if message.is_api_error {
        return Some("error");
    }
    match message.stop_reason.as_deref()? {
        "end_turn" | "stop" | "stop_sequence" => Some("completed"),
        "tool_use" | "tool_calls" => Some("tool-calls-pending"),
        _ => Some("unknown"),
    }
}
