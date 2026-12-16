//! 工具进度的公开发布：运行中的调用把进度快照作为公开领域事件发布一次。
//!
//! 工具运行时是进度的发布方。调用位置（会话、消息）由调用方在提交调用时经
//! `CallContext` 给出；归属解析和落盘由总线在接收侧按会话目录完成。缺少会话
//! 或消息时跳过发布，不影响调用本身：插件级的进度通知照常发出。

use super::event_envelope::public_envelope;
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use cordis_plugin_sdk::{Context, Event as _};
use core_contracts::CallContext;

#[cfg(test)]
#[path = "../../tests/unit/runtime/progress_publication.rs"]
mod tests;

/// 一次进度上报里由工具给出的五个字段；缺字段或类型不符时不发布。
pub(super) struct ProgressFields {
    pub output: String,
    pub full_output: String,
    pub elapsed_time: f64,
    pub line_count: u64,
    pub byte_count: u64,
}

impl ProgressFields {
    pub fn parse(delta: &serde_json::Value) -> Option<Self> {
        Some(Self {
            output: delta.get("output")?.as_str()?.to_owned(),
            full_output: delta.get("fullOutput")?.as_str()?.to_owned(),
            elapsed_time: delta.get("elapsedTime")?.as_f64()?,
            line_count: delta.get("lineCount")?.as_u64()?,
            byte_count: delta.get("byteCount")?.as_u64()?,
        })
    }
}

/// 发布一条进度事件。返回 `false` 表示这次调用不具备发布条件，已跳过。
pub(super) fn publish_progress(
    context: &Context,
    request: &CallContext,
    call_id: &str,
    fields: &ProgressFields,
) -> bool {
    let Some(session_id) = request.session_id.as_ref() else {
        return false;
    };
    let Some(message_id) = request.tool_message_id.as_deref() else {
        return false;
    };
    let payload = ev::ToolCallProgress {
        session_id: session_id.clone().into(),
        message_id: message_id.to_owned(),
        call_id: call_id.to_owned(),
        output: fields.output.clone(),
        full_output: fields.full_output.clone(),
        elapsed_time: fields.elapsed_time,
        line_count: fields.line_count,
        byte_count: fields.byte_count,
    };
    let event = public_envelope(
        ev::ToolCallProgressEvent::NAME,
        session_id.as_str(),
        payload,
    );
    context
        .emit::<ev::ToolCallProgressEvent>(event)
        .map(|_| true)
        .unwrap_or(false)
}
