//! 可信本机运维报告的只读投影。

use super::Client;
use crate::{ClientError, RecoveryStatus, plugin_operator::valid_component};
use agent_contracts::EventCursor;
use http::Method;
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::HashSet;

const SESSION_LIMIT: usize = 50;
const ISSUE_LIMIT: usize = 8;
const PLUGIN_ISSUE_LIMIT: usize = 64;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct RecoveryReport {
    #[serde(flatten)]
    pub summary: RecoveryStatus,
    pub unknown_side_effects: usize,
    pub global_issues: Vec<RecoveryIssueEvidence>,
    pub global_issues_truncated: bool,
    pub sessions: Vec<RecoverySessionEvidence>,
    pub sessions_truncated: bool,
    /// 字段缺失表示服务端未提供插件恢复证据，空列表表示提供了证据但没有问题。
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_plugin_issues"
    )]
    pub plugin_recovery_issues: Option<Vec<PluginRecoveryIssueEvidence>>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PluginRecoveryIssueEvidence {
    pub plugin_id: String,
    pub version: String,
    pub code: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct RecoverySessionEvidence {
    pub session_id: String,
    /// 本次扫描观察到的末尾事件位置，存在问题时不可将它作为已验证的恢复游标。
    pub observed_event_cursor: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub snapshot: Option<RecoverySnapshotEvidence>,
    pub recoverable_turns: usize,
    pub unknown_side_effects: usize,
    pub issues: Vec<RecoveryIssueEvidence>,
    pub issues_truncated: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct RecoverySnapshotEvidence {
    pub snapshot_id: String,
    pub sequence: i64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct RecoveryIssueEvidence {
    pub code: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub sequence: Option<i64>,
}

impl Client {
    /// 读取可信启动器权限下的本机恢复证据。
    pub async fn recovery_report(&self) -> Result<RecoveryReport, ClientError> {
        let report: RecoveryReport = self
            .transport
            .json(Method::GET, "/api/v1/recovery/report", None)
            .await?;
        report.validate()?;
        Ok(report)
    }
}

impl RecoveryReport {
    fn validate(&self) -> Result<(), ClientError> {
        let count = self.sessions.len();
        if count > SESSION_LIMIT
            || count > self.summary.sessions_checked
            || self.sessions_truncated != (count < self.summary.sessions_checked)
            || !matches!(self.summary.state.as_str(), "Ready" | "RecoveryError")
        {
            return Err(ClientError::Protocol("invalid recovery report summary"));
        }
        let mut seen_sessions = HashSet::with_capacity(count);
        let mut remaining_turns = self.summary.recoverable_turns;
        if !valid_issues(&self.global_issues) {
            return Err(ClientError::Protocol("invalid global recovery evidence"));
        }
        if self
            .plugin_recovery_issues
            .as_deref()
            .is_some_and(|issues| !valid_plugin_issues(issues))
        {
            return Err(ClientError::Protocol("invalid plugin recovery evidence"));
        }
        let mut remaining_issues = self
            .summary
            .issues
            .checked_sub(self.global_issues.len())
            .ok_or(ClientError::Protocol("invalid recovery issue count"))?;
        let mut remaining_unknown = self.unknown_side_effects;
        for session in &self.sessions {
            if !session.valid() || !seen_sessions.insert(session.session_id.as_str()) {
                return Err(ClientError::Protocol("invalid recovery session evidence"));
            }
            // 逐条扣除已投影的数量，不允许详情超过汇总或在求和时溢出。
            remaining_turns = remaining_turns
                .checked_sub(session.recoverable_turns)
                .ok_or(ClientError::Protocol("invalid recovery turn count"))?;
            remaining_issues = remaining_issues
                .checked_sub(session.issues.len())
                .ok_or(ClientError::Protocol("invalid recovery issue count"))?;
            remaining_unknown = remaining_unknown
                .checked_sub(session.unknown_side_effects)
                .ok_or(ClientError::Protocol("invalid unknown side-effect count"))?;
        }
        Ok(())
    }
}

impl RecoverySessionEvidence {
    fn valid(&self) -> bool {
        safe_id(&self.session_id, 128)
            && EventCursor::parse(&self.observed_event_cursor).is_ok_and(|cursor| {
                cursor.session_id().as_str() == self.session_id
                    && cursor.to_string() == self.observed_event_cursor
            })
            && self.snapshot.as_ref().is_none_or(|snapshot| {
                safe_id(&snapshot.snapshot_id, 256) && snapshot.sequence >= 0
            })
            && valid_issues(&self.issues)
    }
}

fn deserialize_plugin_issues<'de, D>(
    deserializer: D,
) -> Result<Option<Vec<PluginRecoveryIssueEvidence>>, D::Error>
where
    D: Deserializer<'de>,
{
    // 错误只描述证据类别。解析错误也不能把无效字段值回传给 CLI。
    Vec::deserialize(deserializer)
        .map(Some)
        .map_err(|_| serde::de::Error::custom("invalid plugin recovery evidence"))
}

fn valid_plugin_issues(issues: &[PluginRecoveryIssueEvidence]) -> bool {
    if issues.len() > PLUGIN_ISSUE_LIMIT {
        return false;
    }
    let mut seen = HashSet::with_capacity(issues.len());
    issues.iter().all(|issue| {
        let host = match issue.code.as_str() {
            "worker_startup_failed" | "worker_package_unavailable" => "worker",
            "wasi_startup_failed" | "wasi_package_unavailable" => "wasi",
            _ => return false,
        };
        // 同一插件版本在一个宿主只接受一条记录。不同宿主各有独立结果。
        valid_component(&issue.plugin_id)
            && issue.version.len() <= 128
            && semver::Version::parse(&issue.version).is_ok()
            && seen.insert((issue.plugin_id.as_str(), issue.version.as_str(), host))
    })
}

fn valid_issues(issues: &[RecoveryIssueEvidence]) -> bool {
    issues.len() <= ISSUE_LIMIT
        && issues.iter().all(|issue| {
            issue.sequence.is_none_or(|sequence| sequence >= 0)
                && !issue.code.is_empty()
                && issue.code.len() <= 64
                && issue
                    .code
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        })
}

fn safe_id(value: &str, maximum: usize) -> bool {
    !value.trim().is_empty() && value.len() <= maximum && !value.chars().any(char::is_control)
}
