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
    /// 变更后的工作目录。
    pub directory: PathBuf,
    /// 目标目录是否受信任。信任检查尚未接入（见
    /// [`SessionMetaCwdApi::set_cwd`](crate::session::session_meta_cwd::SessionMetaCwdApi::set_cwd) 的
    /// `TODO(trust-check)`），当前恒为 `true`，表示没有被信任检查拦截。
    pub trusted: bool,
}

/// `cd` 的错误。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CwdError {
    /// 目标目录不存在、不是目录或不是绝对路径。
    InvalidDirectory(PathBuf),
    /// 目标目录未受信任，且调用方未置 `trust=true`（HTTP 403）。信任检查接入后才会产生。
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
    /// 切换后的目录是否受信任；信任检查接入前恒为 `true`（见 [`CwdChange::trusted`]）。
    pub trusted: bool,
}
