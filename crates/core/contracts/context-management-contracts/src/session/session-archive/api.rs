//! session-archive 的业务 trait 接口。

use crate::BoxFuture;
use crate::SessionId;
use crate::session::session_archive::{ArchiveError, DeleteReport};
use std::time::Duration;

/// session-archive 的业务接口，提供会话的归档与删除。
pub trait SessionArchiveApi: Send + Sync {
    /// 归档或取消归档会话。归档为标签语义：写入 `archived` 保留字标签，列表默认过滤、`include_archived` 时可见；取消归档即移除标签，不删除任何数据。
    /// # 参数
    /// - `session_id`：目标会话 ID。
    /// - `archived`：`true` 归档会话，`false` 取消归档。
    /// # 返回值
    /// 成功返回 `Ok(())`。会话 ID 无效返回 `InvalidSessionId`，会话不存在返回 `NotFound`，持久化失败返回 `Persistence`。
    fn archive_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        archived: bool,
    ) -> BoxFuture<'a, Result<(), ArchiveError>>;

    /// 删除会话：置删除标记建立屏障（拦截在途异步写入，防已删文件被重建）→ 等待标题生成落地（≤5s）→ 异步释放会话 → 移除转录文件；转录删除屏障由 transcript 处理，元数据记录由 session-meta 清理。
    /// # 参数
    /// - `session_id`：目标会话 ID。
    /// - `timeout`：删除屏障超时，即等待在途资源收尾的最长时限；超时后强制推进，未收尾资源列入报告。
    /// # 返回值
    /// 删除报告，含会话代次、转录是否已移除及超时后仍未收尾的资源清单。
    /// 会话 ID 无效返回 `InvalidSessionId`（不触碰磁盘），会话不存在返回 `NotFound`，持久化失败返回 `Persistence`。
    fn delete_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        timeout: Duration,
    ) -> BoxFuture<'a, Result<DeleteReport, ArchiveError>>;
}
