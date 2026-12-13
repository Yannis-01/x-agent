//! 文件变更的公开发布：把一次调用提交的文件变更写入会话事件流。
//!
//! 工具运行时是 `file.edited` 与 `file.watcher.updated` 的发布方。两者描述同一次
//! 变更：前者说明是哪个工具改了哪个文件，后者说明文件系统层面的操作类型。调用
//! 位置（会话、轮次、代理实例、消息）由调用方在提交调用时经 `CallContext` 给出；
//! 事件的名称与线格式由宿主投影给出，运行时不持有。缺少任一项，或会话尚未绑定
//! 事件作用域时跳过发布，不影响调用本身。

use cordis_plugin_sdk::Context;
use core_contracts::CallContext;
use core_runtime_services::{
    event_scopes::EventScopesService,
    runtime_public_events::{
        FileEditOperation, RuntimePublicEvent, RuntimePublicEvents, ToolCallFileEdit,
    },
};
use std::time::{SystemTime, UNIX_EPOCH};
use tool_execution_contracts::ToolFileEdit;

/// 发布一条文件变更的两个事件。返回发布成功的事件数；缺少发布条件时为 0。
pub(super) fn publish_file_edit(
    context: &Context,
    request: &CallContext,
    call_id: &str,
    execution: &str,
    tool_name: &str,
    edit: &ToolFileEdit,
) -> usize {
    let Some(session_id) = request.session_id.as_ref() else {
        return 0;
    };
    let Some(turn_id) = request.turn_id.as_ref() else {
        return 0;
    };
    let Some(agent_instance_id) = request.agent_instance_id.as_deref() else {
        return 0;
    };
    let Ok(scopes) = context.get::<EventScopesService>() else {
        return 0;
    };
    let session_scope = match scopes.call(|service, _| service.0.session(session_id.as_str())) {
        Ok(Some(scope)) => scope,
        _ => return 0,
    };
    let Ok(projection) = context.get::<RuntimePublicEvents>() else {
        return 0;
    };
    let operation = match edit {
        ToolFileEdit::Created { .. } => FileEditOperation::Add,
        ToolFileEdit::Changed { .. } => FileEditOperation::Change,
    };
    let event = ToolCallFileEdit {
        session_id: session_id.clone(),
        call_id: call_id.to_owned(),
        tool_name: tool_name.to_owned(),
        path: edit.path().to_owned(),
        operation,
    };
    [
        RuntimePublicEvent::FileEdited(event.clone()),
        RuntimePublicEvent::FileWatcherUpdated(event),
    ]
    .into_iter()
    .filter(|event| {
        let projected = projection.call(|service, _| (service.project)(event));
        let Ok(Ok(Some(input))) = projected else {
            return false;
        };
        let issued = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos().min(i64::MAX as u128) as i64)
            .unwrap_or_default();
        let key = format!("{execution}:{issued}:{}", input.event_type);
        // 每个事件用自己的工具级作用域，关闭一个不影响另一个。
        let tool_scope = session_scope
            .turn(turn_id.to_string(), execution.to_owned())
            .agent(agent_instance_id.to_owned())
            .tool(call_id.to_owned());
        let written = tool_scope.publish_sync(key, issued, input.event_type, input.payload);
        tool_scope.close();
        written.is_ok()
    })
    .count()
}

#[cfg(test)]
#[path = "../../tests/unit/runtime/file_edit_publication.rs"]
mod tests;
