//! 工具进度的公开发布：把运行中的调用的进度写入会话事件流。
//!
//! 工具运行时是 `session.next.tool.progress` 的发布方。调用位置（会话、轮次、
//! 代理实例、消息）由调用方在提交调用时经 `CallContext` 给出；发布时按这些信息
//! 还原工具级作用域。缺少任一项，或会话尚未绑定事件作用域时跳过发布，不影响
//! 调用本身：插件级的进度通知照常发出。

use cordis_plugin_sdk::Context;
use core_contracts::CallContext;
use core_runtime_services::{
    event_scopes::EventScopesService,
    runtime_public_events::{RuntimePublicEvent, RuntimePublicEvents, ToolCallProgress},
};
use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

static PUBLICATION_SEQUENCE: AtomicU64 = AtomicU64::new(0);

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
    execution: &str,
    fields: &ProgressFields,
) -> bool {
    let Some(session_id) = request.session_id.as_ref() else {
        return false;
    };
    let Some(turn_id) = request.turn_id.as_ref() else {
        return false;
    };
    let Some(agent_instance_id) = request.agent_instance_id.as_deref() else {
        return false;
    };
    let Some(message_id) = request.tool_message_id.as_deref() else {
        return false;
    };
    let Ok(scopes) = context.get::<EventScopesService>() else {
        return false;
    };
    let session_scope = match scopes.call(|service, _| service.0.session(session_id.as_str())) {
        Ok(Some(scope)) => scope,
        _ => return false,
    };
    let Ok(projection) = context.get::<RuntimePublicEvents>() else {
        return false;
    };
    let projected = projection.call(|service, _| {
        (service.project)(&RuntimePublicEvent::ToolProgress(ToolCallProgress {
            session_id: session_id.clone(),
            message_id: message_id.to_owned(),
            call_id: call_id.to_owned(),
            output: fields.output.clone(),
            full_output: fields.full_output.clone(),
            elapsed_time: fields.elapsed_time,
            line_count: fields.line_count,
            byte_count: fields.byte_count,
        }))
    });
    let input = match projected {
        Ok(Ok(Some(input))) => input,
        _ => return false,
    };
    let tool_scope = session_scope
        .turn(turn_id.to_string(), execution.to_owned())
        .agent(agent_instance_id.to_owned())
        .tool(call_id.to_owned());
    let issued = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos().min(i64::MAX as u128) as i64)
        .unwrap_or_default();
    let sequence = PUBLICATION_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let key = format!("{execution}:{issued}:{sequence}");
    let written = tool_scope.publish_sync(key, issued, input.event_type, input.payload);
    tool_scope.close();
    written.is_ok()
}
