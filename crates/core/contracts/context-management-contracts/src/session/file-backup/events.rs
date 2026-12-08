//! file-backup 的事件载荷。
//!
//! `file-history/updated` 由 file-backup 发布。文件编辑不再新增事件：file-backup 订阅
//! hook-management 的 `PostToolUse` 事件，按工具参数识别 Edit/Write 并建立变更记录。

/// `file-history/updated` 的载荷：固定为空对象（历史版本曾带全量状态副本，导致事件膨胀）。
pub type FileHistoryUpdatedPayload = ();
