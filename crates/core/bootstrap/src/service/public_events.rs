pub(super) use codeagent_plugin_sdk_integration::plugin::public_events::{
    ErasedMapping, EventMapping, Notification, NotificationScope, PublicEventAdapters,
    PublicEventAdaptersPlugin,
};
use core_contracts::sse_event::EventAppendError;

pub(super) fn catalog()
-> Result<codeagent_plugin_sdk_integration::sse_event_bus::PublicEventCatalog, EventAppendError> {
    use codeagent_plugin_sdk_integration::sse_event_bus::{EventVisibility, PublicEventCatalog};
    let mut catalog = PublicEventCatalog::default();
    // 公开类型由装配层声明，SSE 只校验目录，不引入任何业务事件类型或查库分支。
    for event_type in [
        "permission.asked",
        "permission.replied",
        "permission.timeout",
        "permission.mode_changed",
        "permission.rules_updated",
        "working_directories.updated",
        "question.asked",
        "question.replied",
        "question.rejected",
        "todo.updated",
        // 远程新增的任务通知也需登记，才能通过 Scope 桥接进入持久事件日志。
        "task.started",
        "task.progress",
        "task.notification",
        "session.created",
        "session.deleted",
        "session.next.deleted",
        "session.updated",
        "session.state_changed",
        "session.idle",
        "session.completed",
        "session.error",
        "session.status",
        "session.queued_command_snapshot",
        "session.queued_command_consumed",
        "message.created",
        "message.updated",
        "message.removed",
        "session.reverted",
        "file_history.updated",
        "message.part.delta",
        "message.part.updated",
        "session.next.tool.progress",
        "session.next.compaction.started",
        "session.next.compaction.delta",
        "session.next.compaction.ended",
        "session.compacted",
        "compact_boundary",
    ] {
        catalog.register(event_type, EventVisibility::Workspace)?;
    }
    for event_type in [
        "global.config.updated",
        "server.instance.disposed",
        "server.reloaded",
    ] {
        catalog.register(event_type, EventVisibility::Process)?;
    }
    Ok(catalog)
}
