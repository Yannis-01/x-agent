use crate::session::file_backup::FileHistoryUpdatedPayload;
use cordis_rs::Event;

/// 文件历史快照或跟踪状态发生变化时发布的 Cordis 事件 `file-history/updated`，通过 `emit` 分发，载荷为空。
pub struct FileHistoryUpdatedEvent;

impl Event for FileHistoryUpdatedEvent {
    const NAME: &'static str = "file-history/updated";
    type Args = FileHistoryUpdatedPayload;
    type Output = ();
}
