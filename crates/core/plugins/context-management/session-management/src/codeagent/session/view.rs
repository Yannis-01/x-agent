//! 会话消息给界面的片段（`core-wire` 的 `Part` JSON 形状）。消息接口和实时推送共用这一份，
//! 保证两处的片段形状一致。
//!
//! 会话消息（system、user、assistant、tool）的片段由内容块决定，需要合并工具结果，留在
//! `session_http` 里；附件和扩展消息的片段由消息上的片段类型和元数据按固定规则得到，放在这里。

use context_management_contracts::session::{AttachmentMessage, PartKind};
use context_management_contracts::transcript::PartKindExt;
use core_wire::events::message::Part;
use serde_json::{Value, json};

/// Live input and transcript reads address the same part by its original block index.
pub fn text_part(session_id: &str, message_id: &str, index: usize, text: &str) -> Value {
    json!({
        "id": format!("{message_id}-{index}"),
        "sessionID": session_id,
        "messageID": message_id,
        "type": "text",
        "text": text,
    })
}

/// 附件或扩展消息给界面的片段，只有一条。
///
/// 片段类型取消息的 `part_kind`：元数据是对象时，它的字段就是片段的字段；元数据是字符串且
/// 片段类型为 `Text` 或 `Reasoning` 时，片段的文本就是这段字符串。标识字段（`id`、
/// `sessionID`、`messageID`、`type`）在这里补齐，元数据里的同名字段以这里为准。
///
/// 没有片段类型、元数据与片段类型不匹配、或者拼出的片段不是接口协议里合法的 `Part` 时返回
/// `None`：这条消息不出现在界面上。
pub fn attachment_parts(session_id: &str, attachment: &AttachmentMessage) -> Option<Vec<Value>> {
    let part_kind = attachment.part_kind?;
    let mut part = match &attachment.content {
        Value::String(text) if matches!(part_kind, PartKind::Text | PartKind::Reasoning) => {
            let mut part = json!({ "text": text });
            // 线上的推理片段必须带起始时间：取消息头的创建时间。
            if matches!(part_kind, PartKind::Reasoning) {
                part["time"] = json!({ "start": created_millis(&attachment.head.timestamp) });
            }
            part
        }
        Value::Object(fields) => Value::Object(fields.clone()),
        _ => return None,
    };
    let message_id = &attachment.head.id.0;
    let fields = part.as_object_mut()?;
    for (key, value) in [
        ("id", Value::String(format!("{message_id}-0"))),
        ("sessionID", Value::String(session_id.to_owned())),
        ("messageID", Value::String(message_id.clone())),
        ("type", Value::String(part_kind.as_str().to_owned())),
    ] {
        fields.insert(key.to_owned(), value);
    }
    serde_json::from_value::<Part>(part.clone()).ok()?;
    Some(vec![part])
}

/// 时间戳转毫秒（`core-wire` 用 `f64` 表示的 Unix 毫秒）。解析失败时用 0。
fn created_millis(timestamp: &str) -> f64 {
    chrono::DateTime::parse_from_rfc3339(timestamp)
        .map(|time| time.timestamp_millis() as f64)
        .unwrap_or_default()
}
