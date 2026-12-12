//! session-meta-cwd 的属性与事件声明。

use crate::SessionId;
use crate::session::SessionResponse;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// `cd` 切换工作目录的结果。
#[derive(Clone, Debug)]
pub struct CwdChange {
    /// 更新后的会话对象。
    pub session: SessionResponse,
    /// 变更前的工作目录。
    pub previous_directory: PathBuf,
    /// 变更后的工作目录：已在 `cd` 的校验阶段解析成规范写法（不含 `.` / `..`），与 session-meta、
    /// `session/cwd_change` 事件及响应里的取值一致。
    pub directory: PathBuf,
    /// 目标目录是否受信任：取信任来源的真实判定，不取「是否被拦下」。调用方以 `trust=true` 声明
    /// 信任、强行切到未受信任的目录时为 `false`；信任来源缺席或查询失败同样为 `false`（见
    /// [`SessionMetaCwdApi::set_cwd`](crate::session::session_meta_cwd::SessionMetaCwdApi::set_cwd)）。
    pub trusted: bool,
}

/// `cd` 的错误。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CwdError {
    /// 目标目录不存在、不是目录或不是绝对路径。
    InvalidDirectory(PathBuf),
    /// 目标目录未受信任，且调用方未置 `trust=true`（HTTP 403）。
    NotTrusted(PathBuf),
    /// 会话不存在。
    NotFound,
    /// 转录迁移失败：会话工作目录保持原值，无半迁移状态。
    Migration(String),
}

/// `session/cwd_change` 事件的载荷：会话的当前工作目录已切换。
///
/// 只陈述目录从哪里切到了哪里，不针对任何消费方：需要响应的插件自行订阅该事件。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCwdChangePayload {
    /// 目标会话 ID。
    pub session_id: SessionId,
    /// 变更前的工作目录。
    pub previous_directory: PathBuf,
    /// 切换后的工作目录。
    pub directory: PathBuf,
    /// 切换后的目录是否受信任（口径同 [`CwdChange::trusted`]）。
    pub trusted: bool,
}
