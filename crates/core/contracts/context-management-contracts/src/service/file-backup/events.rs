use crate::session::file_backup::FileHistoryUpdatedPayload;
use cordis_rs::Event;
use core_domain_events::EventEnvelope;

/// `session-management/file-history/updated`，文件历史快照或跟踪状态发生变化时通过 `emit` 分发；
/// 业务属性为空，会话归属在外层 `session_id`。
pub struct FileHistoryUpdatedEvent;

impl Event for FileHistoryUpdatedEvent {
    const NAME: &'static str = "session-management/file-history/updated";
    type Args = EventEnvelope<FileHistoryUpdatedPayload>;
    type Output = ();
}
