//后续删除start
//! 把模型回复的内容块转换成 `message.part.updated` 事件里的 part 快照。
//!
//! 这里只做数据转换，不发布事件；发布时机由 `part_events_invoke.rs` 决定。
//! 字段取值与参考实现保持一致：正文和推理块的 `time.start` 是块开始的时间，
//! 推理块完成时带有 `time.end`；工具块在模型输出完成时状态为运行中。

use core_wire::events::message::{
    Part, ReasoningPart, ReasoningPartTime, ReasoningPartType, TextPart, TextPartTime,
    TextPartType, ToolPart, ToolPartType, ToolState, ToolStateCompleted, ToolStateCompletedStatus,
    ToolStateCompletedTime, ToolStateError, ToolStateErrorStatus, ToolStateErrorTime, ToolStateRunning,
    ToolStateRunningStatus, ToolStateRunningTime,
};
use serde_json::Value;
use std::collections::BTreeMap;

/// 一个内容块在事件里的公共身份：所属会话、所属消息，以及它在消息内的标识。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PartIdentity {
    /// 内容块所属会话的标识。
    pub session_id: String,
    /// 内容块所属助手消息的标识；一次模型回复里的所有内容块共用。
    pub message_id: String,
    /// 内容块的标识，形如 `prt_<块索引>`。
    pub part_id: String,
}

/// 正文块开始时的快照：文字为空，只有开始时间。
pub(super) fn text_started(identity: &PartIdentity, started_at_ms: u64) -> Part {
    Part::TextPart(TextPart {
        id: identity.part_id.clone(),
        session_id: identity.session_id.clone(),
        message_id: identity.message_id.clone(),
        field_type: TextPartType::Text,
        text: String::new(),
        synthetic: None,
        ignored: None,
        time: Some(TextPartTime {
            start: started_at_ms as f64,
            end: None,
        }),
        metadata: None,
    })
}

/// 正文块完成时的快照：带完整文字和起止时间。
pub(super) fn text_completed(identity: &PartIdentity, text: &str, time: PartTime) -> Part {
    Part::TextPart(TextPart {
        id: identity.part_id.clone(),
        session_id: identity.session_id.clone(),
        message_id: identity.message_id.clone(),
        field_type: TextPartType::Text,
        text: text.to_owned(),
        synthetic: None,
        ignored: None,
        time: Some(TextPartTime {
            start: time.started_at_ms as f64,
            end: Some(time.ended_at_ms as f64),
        }),
        metadata: None,
    })
}

/// 推理块开始时的快照：文字为空，只有开始时间。
pub(super) fn reasoning_started(identity: &PartIdentity, started_at_ms: u64) -> Part {
    Part::ReasoningPart(ReasoningPart {
        id: identity.part_id.clone(),
        session_id: identity.session_id.clone(),
        message_id: identity.message_id.clone(),
        field_type: ReasoningPartType::Reasoning,
        text: String::new(),
        metadata: None,
        time: ReasoningPartTime {
            start: started_at_ms as f64,
            end: None,
        },
    })
}

/// 推理块完成时的快照：带完整文字、起止时间，以及模型给出的签名。
///
/// `signature` 是模型对推理内容的签名，只有部分模型提供；wire 结构没有独立的签名字段，
/// 所以放进 `metadata`。
pub(super) fn reasoning_completed(
    identity: &PartIdentity,
    thinking: &str,
    signature: Option<&str>,
    time: PartTime,
) -> Part {
    let metadata = signature.map(|signature| {
        BTreeMap::from([("signature".to_owned(), Value::String(signature.to_owned()))])
    });
    Part::ReasoningPart(ReasoningPart {
        id: identity.part_id.clone(),
        session_id: identity.session_id.clone(),
        message_id: identity.message_id.clone(),
        field_type: ReasoningPartType::Reasoning,
        text: thinking.to_owned(),
        metadata,
        time: ReasoningPartTime {
            start: time.started_at_ms as f64,
            end: Some(time.ended_at_ms as f64),
        },
    })
}

/// 工具块在模型输出完成时的快照：工具调用已解析完整，但还没有开始执行。
pub(super) fn tool_ready(
    identity: &PartIdentity,
    call_id: &str,
    tool: &str,
    input: &Value,
    started_at_ms: u64,
) -> Part {
    Part::ToolPart(ToolPart {
        id: identity.part_id.clone(),
        session_id: identity.session_id.clone(),
        message_id: identity.message_id.clone(),
        field_type: ToolPartType::Tool,
        call_id: call_id.to_owned(),
        tool: tool.to_owned(),
        state: ToolState::Running(ToolStateRunning {
            status: ToolStateRunningStatus::Running,
            input: tool_input(input),
            title: None,
            metadata: None,
            time: ToolStateRunningTime {
                start: started_at_ms as f64,
            },
            elapsed_since_last_activity_ms: None,
        }),
        metadata: None,
    })
}

/// 工具执行成功的快照：状态为已完成，带上工具输出。
pub(super) fn tool_completed(
    identity: &PartIdentity,
    call_id: &str,
    tool: &str,
    input: &Value,
    output: &str,
    started_at_ms: u64,
    ended_at_ms: u64,
) -> Part {
    let state = ToolState::Completed(ToolStateCompleted {
        status: ToolStateCompletedStatus::Completed,
        input: tool_input(input),
        output: output.to_owned(),
        title: String::new(),
        metadata: BTreeMap::new(),
        time: ToolStateCompletedTime {
            start: started_at_ms as f64,
            end: ended_at_ms as f64,
            compacted: None,
        },
        attachments: None,
    });
    tool_part(identity, call_id, tool, state)
}

/// 工具没有产生结果的快照：状态为出错，带上原因。
pub(super) fn tool_failed(
    identity: &PartIdentity,
    call_id: &str,
    tool: &str,
    input: &Value,
    error: &str,
    started_at_ms: u64,
    ended_at_ms: u64,
) -> Part {
    let state = ToolState::Error(ToolStateError {
        status: ToolStateErrorStatus::Error,
        input: tool_input(input),
        error: error.to_owned(),
        metadata: None,
        time: ToolStateErrorTime {
            start: started_at_ms as f64,
            end: ended_at_ms as f64,
        },
    });
    tool_part(identity, call_id, tool, state)
}

fn tool_part(identity: &PartIdentity, call_id: &str, tool: &str, state: ToolState) -> Part {
    Part::ToolPart(ToolPart {
        id: identity.part_id.clone(),
        session_id: identity.session_id.clone(),
        message_id: identity.message_id.clone(),
        field_type: ToolPartType::Tool,
        call_id: call_id.to_owned(),
        tool: tool.to_owned(),
        state,
        metadata: None,
    })
}

/// 工具调用参数转换成事件使用的键值表；参数不是对象时给出空表。
fn tool_input(input: &Value) -> BTreeMap<String, Value> {
    match input {
        Value::Object(fields) => fields
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
        _ => BTreeMap::new(),
    }
}

/// 一个内容块的起止时间，取 Unix 纪元起的毫秒数。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PartTime {
    /// 块开始的时间：第一个属于该块的分片到达的时刻。
    pub started_at_ms: u64,
    /// 块完成的时间：完成分片到达的时刻。
    pub ended_at_ms: u64,
}

/// 取当前时间，返回 Unix 纪元起的毫秒数；系统时间早于纪元时为 0。
pub(super) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|passed| u64::try_from(passed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}
//后续删除end
