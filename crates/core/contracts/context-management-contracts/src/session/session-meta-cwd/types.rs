//! session-meta-cwd 的属性与事件声明。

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
    /// `session-management/session/cwd_change` 事件及响应里的取值一致。
    pub directory: PathBuf,
    /// 目标目录是否受信任：切换后信任存储里目标目录的判定。调用方以 `trust=true` 声明信任并
    /// 成功保存后为 `true`；未声明或声明 `trust=false` 时按信任存储的真实判定，查询来源缺席或
    /// 查询失败时为 `false`（见
    /// [`SessionMetaCwdApi::set_cwd`](crate::session::session_meta_cwd::SessionMetaCwdApi::set_cwd)）。
    pub trusted: bool,
}

/// `cd` 的错误。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CwdError {
    /// 目标目录不存在、不是目录或不是绝对路径。
    InvalidDirectory(PathBuf),
    /// 目标目录未受信任，且调用方显式声明 `trust=false`（HTTP 403）。
    NotTrusted(PathBuf),
    /// 会话不存在。
    NotFound,
    /// 迁移或作用域改绑失败：会话工作目录保持原值（或已回滚到原值），无半迁移状态。
    Migration(String),
}

/// 工作目录变化的类别，区分真实会话目录切换与只影响运行时当前目录的 Worktree 切换。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CwdChangeKind {
    /// 真实会话工作目录变化（`cd`）：转录迁移、持久 `cwd` 元数据与事件作用域随之变化。
    SessionDirectory,
    /// 仅运行时当前目录变化（Worktree 进入/退出/恢复）：真实会话目录、转录位置与作用域不变。
    RuntimeDirectory,
}

/// `session-management/session/cwd_change` 事件的业务属性：会话的当前工作目录已切换；会话归属在外层。
///
/// 只陈述目录从哪里切到了哪里，不针对任何消费方：需要响应的插件自行订阅该事件。通过
/// [`SessionCwdChangePayload::kind`] 区分真实会话目录变化与 Worktree 的运行时目录变化；只在
/// 真实会话目录变化时需要响应的消费方应忽略 `RuntimeDirectory`。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCwdChangePayload {
    /// 目录变化的类别。
    pub kind: CwdChangeKind,
    /// 变更前的工作目录。
    pub previous_directory: PathBuf,
    /// 切换后的工作目录。
    pub directory: PathBuf,
    /// 切换后的目录是否受信任（口径同 [`CwdChange::trusted`]）。
    pub trusted: bool,
}
