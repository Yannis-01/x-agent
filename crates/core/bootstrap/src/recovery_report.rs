//! 本机运维的恢复证据投影。普通消费端仍使用聚合入口。
//!
//! 尚未迁出到运维插件：本模块依赖组合根占位实现里的恢复证据服务
//! （`mock_runtime::recovery`）、宿主访问租约 `LocalAccess`、可信启动器判定
//! 与启动快照的版本号。迁出之前需要先把恢复证据发布为契约服务，并让插件
//! 能通过公开接口取得上述信息。

use crate::mock_runtime::recovery::{RecoveryError, RecoveryServiceError};
use crate::service::{LocalAccess, stop_control::TrustedLauncher};
use crate::{
    ErrorResponse, RecoveryResponse, ServerState, ServiceState,
    persistence::SNAPSHOT_SCHEMA_VERSION,
};
use axum::{
    Extension, Json,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use codeagent_plugin_session_management::storage::{
    RecoveryEvidence, RecoveryIssue, RecoveryReport,
};
use serde::Serialize;
use std::collections::HashMap;

pub(crate) const PATH: &str = "/api/v1/recovery/report";
pub(crate) const SUMMARY_PATH: &str = "/api/v1/recovery";
const SESSION_LIMIT: usize = 50;
const ISSUE_LIMIT: usize = 8;

#[derive(Serialize)]
struct ReportView {
    #[serde(flatten)]
    summary: RecoveryResponse,
    unknown_side_effects: usize,
    global_issues: Vec<IssueEvidence>,
    global_issues_truncated: bool,
    sessions: Vec<SessionEvidence>,
    sessions_truncated: bool,
}

#[derive(Serialize)]
struct SessionEvidence {
    session_id: String,
    observed_event_cursor: String,
    snapshot: Option<SnapshotEvidence>,
    recoverable_turns: usize,
    unknown_side_effects: usize,
    issues: Vec<IssueEvidence>,
    issues_truncated: bool,
}

#[derive(Serialize)]
struct SnapshotEvidence {
    snapshot_id: String,
    sequence: i64,
}

#[derive(Serialize)]
struct IssueEvidence {
    code: String,
    sequence: Option<i64>,
}

#[derive(Default)]
struct SessionNotes<'a> {
    recoverable_turns: usize,
    unknown_side_effects: usize,
    issues: Issues<'a>,
}

#[derive(Default)]
struct Issues<'a> {
    count: usize,
    selected: Vec<&'a RecoveryIssue>,
}

impl<'a> Issues<'a> {
    fn push(&mut self, issue: &'a RecoveryIssue) {
        self.count += 1;
        if self.selected.len() < ISSUE_LIMIT && safe_issue_code(&issue.code) {
            self.selected.push(issue);
        }
    }

    fn view(&self) -> Vec<IssueEvidence> {
        self.selected
            .iter()
            .map(|issue| IssueEvidence {
                code: issue.code.clone(),
                sequence: issue.sequence.filter(|sequence| *sequence >= 0),
            })
            .collect()
    }

    fn truncated(&self) -> bool {
        self.count > self.selected.len()
    }
}

pub(crate) async fn get(
    State(state): State<ServerState>,
    launcher: Option<Extension<TrustedLauncher>>,
    access: Option<Extension<LocalAccess>>,
    mode: Option<Extension<ServiceState>>,
    headers: HeaderMap,
) -> Response {
    if launcher.is_none()
        || access.is_none()
        || headers.contains_key(header::ORIGIN)
        || headers.contains_key(header::COOKIE)
        || headers.contains_key("x-codeagent-csrf")
        || headers
            .keys()
            .any(|name| name.as_str().starts_with("sec-fetch-"))
    {
        return problem(
            StatusCode::FORBIDDEN,
            "permission_denied",
            "a trusted native launcher is required",
            false,
        );
    }
    let Some(evidence) = state.recovery_evidence() else {
        return problem(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "recovery evidence is unavailable",
            false,
        );
    };
    let startup_maintenance = matches!(mode, Some(Extension(ServiceState::Maintenance)));
    let lease = access.map(|Extension(access)| access.instance_lease());
    let result = tokio::task::spawn_blocking(move || {
        // 请求可以先取消，实例锁须一直保留至只读扫描退出。
        let _lease = lease;
        evidence.scan()
    })
    .await
    .unwrap_or(Err(RecoveryServiceError::Unavailable));
    match result {
        Ok(report) => (
            [(header::CACHE_CONTROL, "no-store")],
            Json(project(&report, startup_maintenance)),
        )
            .into_response(),
        Err(error) => scan_problem(error),
    }
}

pub(crate) async fn get_summary(
    State(state): State<ServerState>,
    access: Option<Extension<LocalAccess>>,
    mode: Option<Extension<ServiceState>>,
) -> Response {
    let startup_maintenance = matches!(mode, Some(Extension(ServiceState::Maintenance)));
    let lease = access.map(|Extension(access)| access.instance_lease());
    let hosted = lease.is_some();
    let evidence = state.recovery_evidence();
    let store = state.storage;
    let result = tokio::task::spawn_blocking(move || {
        let _lease = lease;
        if let Some(evidence) = evidence {
            return evidence.scan_summary().map(Some);
        }
        if hosted {
            return Err(RecoveryServiceError::Unavailable);
        }
        // 独立 Router 可以没有运行时装配。生产诊断一律经原生服务读取。
        let Some(store) = store else {
            return Ok(None);
        };
        if let Some(fault) = store.runtime_fault() {
            return Err(RecoveryError::Storage(
                agent_runtime_contracts::recovery::RecoveryStoreError::RuntimeFault(fault),
            )
            .into());
        }
        Ok(Some(
            store
                .scan_recovery(SNAPSHOT_SCHEMA_VERSION)
                .map_err(RecoveryError::from)?,
        ))
    })
    .await
    .unwrap_or(Err(RecoveryServiceError::Unavailable));
    match result {
        Ok(Some(report)) => Json(summary(&report, startup_maintenance)).into_response(),
        Ok(None) => Json(RecoveryResponse {
            state: "Ready".into(),
            sessions_checked: 0,
            issues: 0,
            recoverable_turns: 0,
        })
        .into_response(),
        Err(error) => scan_problem(error),
    }
}

fn project(evidence: &RecoveryEvidence, startup_maintenance: bool) -> ReportView {
    let report = &evidence.report;
    let mut notes = HashMap::<&str, SessionNotes<'_>>::new();
    let mut global_issues = Issues::default();
    for turn in &report.recoverable_turns {
        notes.entry(&turn.session_id).or_default().recoverable_turns += 1;
    }
    for (session, count) in &evidence.unknown_side_effects_by_session {
        notes.entry(session).or_default().unknown_side_effects = *count;
    }
    for issue in &report.issues {
        if let Some(session) = issue.session_id.as_deref() {
            notes.entry(session).or_default().issues.push(issue);
        } else {
            global_issues.push(issue);
        }
    }
    let snapshots: HashMap<_, _> = report
        .last_snapshot_by_session
        .iter()
        .map(|(session, snapshot)| (session.as_str(), snapshot))
        .collect();
    let mut prioritized = Vec::new();
    let mut others = Vec::new();
    for (session, sequence) in &report.last_sequence_by_session {
        if !safe_id(session, 128) || session.contains(':') {
            continue;
        }
        let evidence = notes.get(session.as_str());
        // 优先给出需要处理的会话。每类内部保留存储扫描的标识顺序。
        let bucket = if evidence.is_some() {
            &mut prioritized
        } else {
            &mut others
        };
        if bucket.len() == SESSION_LIMIT {
            continue;
        }
        let snapshot = snapshots
            .get(session.as_str())
            .filter(|snapshot| safe_id(&snapshot.snapshot_id, 256))
            .map(|snapshot| SnapshotEvidence {
                snapshot_id: snapshot.snapshot_id.clone(),
                sequence: snapshot.sequence,
            });
        bucket.push(SessionEvidence {
            session_id: session.clone(),
            observed_event_cursor: format!("{session}:{sequence}"),
            snapshot,
            issues_truncated: evidence.is_some_and(|row| row.issues.truncated()),
            recoverable_turns: evidence.map_or(0, |row| row.recoverable_turns),
            unknown_side_effects: evidence.map_or(0, |row| row.unknown_side_effects),
            issues: evidence.map_or_else(Vec::new, |row| row.issues.view()),
        });
    }
    prioritized.extend(others.into_iter().take(SESSION_LIMIT - prioritized.len()));
    ReportView {
        summary: summary(report, startup_maintenance),
        unknown_side_effects: evidence.unknown_side_effects,
        global_issues: global_issues.view(),
        global_issues_truncated: global_issues.truncated(),
        sessions_truncated: prioritized.len() < report.sessions_checked,
        sessions: prioritized,
    }
}

fn summary(report: &RecoveryReport, startup_maintenance: bool) -> RecoveryResponse {
    RecoveryResponse {
        state: if startup_maintenance {
            "RecoveryError".into()
        } else {
            format!("{:?}", report.state)
        },
        sessions_checked: report.sessions_checked,
        issues: report.issues.len().max(usize::from(startup_maintenance)),
        recoverable_turns: report.recoverable_turns.len(),
    }
}

fn scan_problem(error: RecoveryServiceError) -> Response {
    let maintenance = matches!(
        error,
        RecoveryServiceError::Recovery(RecoveryError::Storage(
            agent_runtime_contracts::recovery::RecoveryStoreError::RuntimeFault(_)
        ))
    );
    // 普通摘要和启动器证据都只暴露稳定错误，避免把数据库路径带入响应。
    let detail = if maintenance {
        "primary storage requires maintenance"
    } else {
        "recovery scan unavailable"
    };
    problem(
        StatusCode::SERVICE_UNAVAILABLE,
        "unavailable",
        detail,
        !maintenance,
    )
}

fn safe_id(value: &str, maximum: usize) -> bool {
    !value.trim().is_empty() && value.len() <= maximum && !value.chars().any(char::is_control)
}

fn safe_issue_code(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

fn problem(status: StatusCode, code: &str, detail: &str, retryable: bool) -> Response {
    (
        status,
        Json(ErrorResponse::new(code, detail, retryable).with_status(status)),
    )
        .into_response()
}

#[cfg(test)]
#[path = "../tests/unit/recovery_report/tests.rs"]
mod tests;
