//! 授权 Session 投影的可信存储读取契约。

use crate::SessionRecovery;
use serde::Serialize;
use std::fmt;

pub struct SessionProjection {
    pub session_id: String,
    pub owner_id: String,
    pub state: String,
    pub state_version: i64,
    pub retention_until: String,
    pub snapshot: Option<SessionProjectionSnapshot>,
    pub branch_catalog: Option<SessionBranchCatalog>,
    pub recovery: Option<SessionRecovery>,
}

pub struct SessionProjectionSnapshot {
    pub snapshot_id: String,
    pub session_id: String,
    pub last_sequence: i64,
    pub snapshot_json: String,
    pub schema_version: String,
}

#[derive(Serialize)]
pub struct SessionBranchCatalog {
    pub last_sequence: i64,
    pub branches: Vec<SessionBranchEntry>,
}

#[derive(Serialize)]
pub struct SessionBranchEntry {
    pub branch_id: String,
    pub parent_branch_id: Option<String>,
    pub latest_fork_event_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionProjectionError;

impl fmt::Display for SessionProjectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("session projection unavailable")
    }
}

impl std::error::Error for SessionProjectionError {}

pub trait SessionProjectionReader: Send + Sync {
    /// 检查当前 Session 是否可见，避免为资格校验加载消息或快照。
    /// 无主体的读取只供已认证的本机启动器检查 Session 是否仍存在。
    fn session_visible(
        &self,
        session_id: &str,
        owner: Option<&str>,
    ) -> Result<bool, SessionProjectionError>;

    /// 校验 Turn 与主体的持久归属。缺失与归属不符都返回 false。
    fn turn_owned(&self, turn_id: &str, owner: &str) -> Result<bool, SessionProjectionError>;

    /// 在同一个存储视图中检查归属并读取投影。None 主体仅用于已认证的本机启动器。
    /// 缺失或不可见的 Session 返回 None。隔离期间不得返回快照或分支目录。
    fn read_session_projection(
        &self,
        session_id: &str,
        owner: Option<&str>,
        schema_version: &str,
    ) -> Result<Option<SessionProjection>, SessionProjectionError>;
}
