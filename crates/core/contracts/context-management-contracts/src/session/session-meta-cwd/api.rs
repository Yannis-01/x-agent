//! session-meta-cwd 的业务 trait 接口。

use crate::BoxFuture;
use crate::SessionId;
use crate::session::session_meta_cwd::{CwdChange, CwdError};
use std::path::PathBuf;

/// session-meta-cwd 的业务接口，提供会话工作目录的切换。
pub trait SessionMetaCwdApi: Send + Sync {
    /// 切换会话工作目录：同会话请求经串行锁排队执行，流程为校验目标目录 → 转录 flush 并迁移到新项目目录 → 经 SessionApi 更新会话工作目录 → 发 `mcp.session_reload`。目标即当前目录时幂等不报错。
    /// # 参数
    /// - `session_id`：目标会话 ID。
    /// - `target_dir`：要切换到的目标目录；纯盘符路径（如 `D:`）先规范化再校验。
    /// # 返回值
    /// 变更结果，含更新后的会话、原目录、新目录及新目录是否受信任。
    /// 目录不存在或无权限返回 `InvalidDirectory`，目录未受信任返回 `NotTrusted`，会话不存在返回 `NotFound`，转录迁移失败返回 `Migration`（保留原目录、不更新会话工作目录、无半迁移状态）。
    fn set_cwd<'a>(
        &'a self,
        session_id: &'a SessionId,
        target_dir: PathBuf,
    ) -> BoxFuture<'a, Result<CwdChange, CwdError>>;
}
