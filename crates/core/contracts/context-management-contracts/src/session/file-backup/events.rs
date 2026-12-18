//! file-backup 的事件业务属性。
//!
//! `session-management/file-history/updated` 由 file-backup 发布，会话归属写在 `EventEnvelope` 外层，
//! 供 SSE 映射到 `file_history.updated`；文件编辑不再新增事件：file-backup 订阅工具完成事件并建立变更记录。

use serde::{Deserialize, Serialize};

/// `session-management/file-history/updated` 的业务属性：没有业务字段（历史版本曾带全量状态副本，导致事件膨胀）。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FileHistoryUpdatedPayload {}
