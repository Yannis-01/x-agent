//! 文件变更的公开发布：把一次调用提交的文件变更作为公开领域事件发布。
//!
//! 工具运行时是 `file.edited` 与 `file.watcher.updated` 的发布方。两者描述同一
//! 次变更：前者说明是哪个工具改了哪个文件，后者说明文件系统层面的操作类型。
//! 调用位置由调用方在提交调用时经 `CallContext` 给出；归属解析和落盘由总线在
//! 接收侧按会话目录完成。缺少会话时跳过发布，不影响调用本身。

use super::event_envelope::public_envelope;
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use cordis_plugin_sdk::{Context, Event as _};
use core_contracts::CallContext;
use tool_execution_contracts::ToolFileEdit;

/// 发布一条文件变更的两个事件（工具视角与文件系统视角）。
/// 返回发布成功的事件数；缺少发布条件时为 0。
pub(super) fn publish_file_edit(
    context: &Context,
    request: &CallContext,
    call_id: &str,
    tool_name: &str,
    edit: &ToolFileEdit,
) -> usize {
    let Some(session_id) = request.session_id.as_ref() else {
        return 0;
    };
    let payload = ev::ToolCallFileEdit {
        session_id: session_id.clone().into(),
        call_id: call_id.to_owned(),
        tool_name: tool_name.to_owned(),
        path: edit.path().to_owned(),
        operation: match edit {
            ToolFileEdit::Created { .. } => ev::FileEditOperation::Add,
            ToolFileEdit::Changed { .. } => ev::FileEditOperation::Change,
        },
    };
    // 两个事件各用一份载荷：同一次变更的两个视角，各自有独立标识。
    let edited = public_envelope(
        ev::ToolCallFileEditedEvent::NAME,
        session_id.as_str(),
        payload.clone(),
    );
    let watcher = public_envelope(
        ev::ToolCallFileWatcherUpdatedEvent::NAME,
        session_id.as_str(),
        payload,
    );
    let mut published = 0;
    if context.emit::<ev::ToolCallFileEditedEvent>(edited).is_ok() {
        published += 1;
    }
    if context
        .emit::<ev::ToolCallFileWatcherUpdatedEvent>(watcher)
        .is_ok()
    {
        published += 1;
    }
    published
}

#[cfg(test)]
#[path = "../../tests/unit/runtime/file_edit_publication.rs"]
mod tests;
