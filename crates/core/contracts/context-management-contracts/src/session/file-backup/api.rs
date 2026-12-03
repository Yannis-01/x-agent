//! file-backup 的业务 trait 接口。

use crate::SessionId;
use crate::session::file_backup::{FileHistoryError, SessionFile, TurnDiff};

/// 文件视图与差异查询。回退由 session-history 通过注册的 BackupService 分发。
pub trait FileBackupApi: Send + Sync {
    /// 获取会话文件列表：以随 file-history-snapshot 落盘的读取记录（readHistory）构建，跨会话切换与重启保留；会话不在内存注册表时先从磁盘恢复。
    /// # 参数
    /// - `session_id`：目标会话 ID。
    /// # 返回值
    /// 文件列表，含路径、大小与最近读取时间；文件历史总开关关闭时返回空列表。软失败契约：会话不存在或无法恢复返回 `SessionNotFound`，I/O 失败返回 `Io`，调用方应降级为空列表并记 warn（HTTP 层 200 语义）。
    fn get_session_files(
        &self,
        session_id: &SessionId,
    ) -> Result<Vec<SessionFile>, FileHistoryError>;

    /// 获取轮次 diff：按 user prompt 分轮，以编辑结果消息判定文件变更，逐 hunk 统计增删行数。
    /// # 参数
    /// - `session_id`：目标会话 ID。
    /// # 返回值
    /// 每轮一条差异记录，含轮次序号、触发消息 ID、约 30 字符的提示预览、增删统计与逐文件的 hunk 及是否新文件。
    /// 软失败契约同 `get_session_files`：会话不存在或无法恢复返回 `SessionNotFound`，I/O 失败返回 `Io`，调用方应降级为空列表并记 warn。
    fn get_turn_diffs(&self, session_id: &SessionId) -> Result<Vec<TurnDiff>, FileHistoryError>;
}
