//! 上下文领域事件到对外通知载荷的投影。
//!
//! 会话插件发布的内部事件只带领域数据（消息、标题、会话 ID）。这里把它们翻译成 `core-wire`
//! 为对应事件定义的结构，供组合根的 SSE 映射用作通知载荷。每个函数只写入有来源的字段，并用
//! `core-wire` 的类型解码一次作为自检：结果不符合定义时返回错误，由调用方丢弃这条事件并记日志。
//!
//! 事件总线随后还会在 `properties` 里附加路由字段 `directory` 与 `ownerID`。它们不在
//! `core-wire` 的定义里，是事件流按所有者和目录过滤事件的依据；严格按 `core-wire` 类型解码的
//! 客户端需要先去掉这两个字段。

use codeagent_plugin_session_management::storage::SessionRecord;
use context_management_contracts::context::context_token_meter::NormalizedTokenUsage;
use context_management_contracts::session::{Message, MessageBlock, MessageRole};
use core_contracts::ModelRef;
use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

/// 没有任何标题来源时的会话标题，与会话查询的标题回退链终点一致。
pub(crate) const DEFAULT_TITLE: &str = "(session)";

/// 没有多项目概念时的项目标识，与会话查询返回的 `projectID` 一致。
const PROJECT_ID: &str = "default";

/// `session.created` 与 `session.updated` 的 `info`：`core-wire` 定义的会话结构。
///
/// `record` 是主存储里的登记信息，`title` 是事件的发布方解析好的显示标题。
pub(crate) fn session_info(
    session_id: &str,
    record: &SessionRecord,
    title: &str,
) -> Result<Value, serde_json::Error> {
    let info = json!({
        "id": session_id,
        "slug": slug(title).unwrap_or_else(|| session_id.to_owned()),
        "projectID": PROJECT_ID,
        "directory": record.directory,
        "title": title,
        "version": env!("CARGO_PKG_VERSION"),
        "time": {
            "created": epoch_seconds(&record.created_at),
            "updated": epoch_seconds(&record.updated_at),
        },
    });
    check::<core_wire::responses::session::Session>(info)
}

/// `message.created` 与 `message.removed` 的 `info`：按角色翻译成 `core-wire` 的消息结构。
///
/// `core-wire` 只有 user 与 assistant 两种消息。工具结果在转录里本来就按 user 消息保存，这里
/// 同样归入 user；system 角色没有对应的线上结构，返回 `Ok(None)`。`model` 是会话当前的模型
/// 选择，用作 user 消息必填的模型与接入标识；没有选择时这两项留空。
pub(crate) fn message_info(
    message: &Message,
    session_id: &str,
    model: Option<&ModelRef>,
) -> Result<Option<Value>, serde_json::Error> {
    let created = message_epoch(&message.timestamp);
    match message.role {
        MessageRole::System => Ok(None),
        MessageRole::User | MessageRole::Tool => {
            let info = json!({
                "id": message.id.0.as_str(),
                "sessionID": session_id,
                "role": "user",
                "time": { "created": created },
                "modelID": model.map(|model| model.model_id.as_str()).unwrap_or_default(),
                "providerID": model.map(|model| model.provider_id.as_str()).unwrap_or_default(),
                "agent": "",
            });
            check::<core_wire::events::message::EventMessageCreatedPropertiesInfo>(info).map(Some)
        }
        MessageRole::Assistant => {
            let mut info = json!({
                "id": message.id.0.as_str(),
                "sessionID": session_id,
                "role": "assistant",
                "time": { "created": created },
            });
            if let Some(usage) = message.usage {
                info["tokens"] = token_usage(usage);
            }
            if message.is_api_error {
                info["error"] = json!({ "message": text_of(message) });
            }
            if let Some(finish) = finish_of(message) {
                info["finish"] = json!(finish);
            }
            check::<core_wire::events::message::EventMessageCreatedPropertiesInfo>(info).map(Some)
        }
    }
}

/// 由标题生成 URL 友好的短标识；标题里没有 ASCII 字母数字时为 `None`。
pub(crate) fn slug(title: &str) -> Option<String> {
    let mut slug = String::new();
    for word in title.split(|character: char| !character.is_ascii_alphanumeric()) {
        if word.is_empty() {
            continue;
        }
        if !slug.is_empty() {
            slug.push('-');
        }
        slug.push_str(&word.to_ascii_lowercase());
    }
    (!slug.is_empty()).then_some(slug)
}

/// SQLite `CURRENT_TIMESTAMP`（UTC，`年-月-日 时:分:秒`）到 Unix 秒；格式不符时为 `None`。
pub(crate) fn epoch_seconds(stamp: &str) -> Option<f64> {
    let bytes = stamp.as_bytes();
    if bytes.len() != 19
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b' '
        || bytes[13] != b':'
    {
        return None;
    }
    let number = |range: std::ops::Range<usize>| stamp.get(range)?.parse::<u8>().ok();
    let date = time::Date::from_calendar_date(
        stamp.get(0..4)?.parse().ok()?,
        time::Month::try_from(number(5..7)?).ok()?,
        number(8..10)?,
    )
    .ok()?;
    let time = time::Time::from_hms(number(11..13)?, number(14..16)?, number(17..19)?).ok()?;
    Some(date.with_time(time).assume_utc().unix_timestamp() as f64)
}

/// 消息时间戳（RFC 3339）到 Unix 秒；解析不了时为 `None`。
fn message_epoch(timestamp: &str) -> Option<f64> {
    let parsed = OffsetDateTime::parse(timestamp, &Rfc3339).ok()?;
    Some(parsed.unix_timestamp() as f64 + f64::from(parsed.nanosecond()) / 1e9)
}

/// 解码一次，确认结果符合 `core-wire` 的定义；通过时原样返回。
fn check<T: serde::de::DeserializeOwned>(value: Value) -> Result<Value, serde_json::Error> {
    serde_json::from_value::<T>(value.clone())?;
    Ok(value)
}

fn token_usage(usage: NormalizedTokenUsage) -> Value {
    json!({
        "input": usage.input_tokens,
        "output": usage.output_tokens,
        "cacheWrite": usage.cache_creation_input_tokens,
        "cacheRead": usage.cache_read_input_tokens,
    })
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

#[cfg(test)]
#[path = "../../tests/unit/service/context_events/tests.rs"]
mod tests;
