//! 持久事件的可信存储读取契约。传输协议在得到完整证据后单独投影。

use std::fmt;

/// 经过存储层读取的持久事实，保留内容引用、摘要及原始时间。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventRecord {
    pub event_id: String,
    pub session_id: String,
    pub turn_id: Option<String>,
    pub sequence: i64,
    pub event_type: String,
    pub event_version: i64,
    pub payload_json: Option<String>,
    pub payload_digest: String,
    pub payload_reference: Option<String>,
    pub occurred_at: String,
}

/// 需要从权威存储复核的恢复证据，绝不凭替换读取器的报告直接执行隔离。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryIssue {
    pub code: String,
    pub session_id: Option<String>,
    pub sequence: Option<i64>,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SessionRecovery {
    pub session_id: String,
    pub state: String,
    pub revision: i64,
    pub issue_code: String,
    pub sequence: Option<i64>,
}

impl SessionRecovery {
    pub fn is_isolated(&self) -> bool {
        matches!(self.state.as_str(), "RecoveryError" | "Recovering")
    }
}

#[derive(Debug)]
pub enum VerifiedEventPage {
    Page(Vec<EventRecord>),
    Invalid(RecoveryIssue),
    Blocked(SessionRecovery),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifiedEventReadError {
    InvalidBounds,
    Unavailable,
}

impl fmt::Display for VerifiedEventReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidBounds => f.write_str("event read bounds are invalid"),
            Self::Unavailable => f.write_str("verified event storage is unavailable"),
        }
    }
}

impl std::error::Error for VerifiedEventReadError {}

/// 内部可信同步读取端口。异步调用方在线程池执行，授权与隔离写入由调用端负责。
pub trait VerifiedEventReader: Send + Sync {
    /// 返回提交高水。缺少 Session 为 None，存在空流水为 Some(0)。
    fn event_head(&self, session: &str) -> Result<Option<i64>, VerifiedEventReadError>;

    fn event_position_exists(
        &self,
        session: &str,
        sequence: i64,
    ) -> Result<bool, VerifiedEventReadError>;

    /// 在一个存储快照中验证并读取有界页面。可额外读取一条用于续页判断。
    fn read_verified_events(
        &self,
        session: &str,
        after_sequence: i64,
        limit: usize,
    ) -> Result<VerifiedEventPage, VerifiedEventReadError>;
}
