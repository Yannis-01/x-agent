//! Bounded, redacted projection of recovery evidence for the local operator.

use agent_runtime_contracts::recovery::{RecoveryEvidence, RecoveryReport};
use core_contracts::RecoveryIssue;
use core_wire::RecoveryResponse;
use serde::Serialize;
use std::collections::HashMap;

pub const SESSION_LIMIT: usize = 50;
const ISSUE_LIMIT: usize = 8;

#[derive(Serialize)]
pub struct ReportView {
    #[serde(flatten)]
    pub summary: RecoveryResponse,
    pub unknown_side_effects: usize,
    pub global_issues: Vec<IssueEvidence>,
    pub global_issues_truncated: bool,
    pub sessions: Vec<SessionEvidence>,
    pub sessions_truncated: bool,
}

#[derive(Serialize)]
pub struct SessionEvidence {
    pub session_id: String,
    pub observed_event_cursor: String,
    pub snapshot: Option<SnapshotEvidence>,
    pub recoverable_turns: usize,
    pub unknown_side_effects: usize,
    pub issues: Vec<IssueEvidence>,
    pub issues_truncated: bool,
}

#[derive(Serialize)]
pub struct SnapshotEvidence {
    pub snapshot_id: String,
    pub sequence: i64,
}

#[derive(Serialize)]
pub struct IssueEvidence {
    pub code: String,
    pub sequence: Option<i64>,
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

pub fn project(evidence: &RecoveryEvidence, startup_maintenance: bool) -> ReportView {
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

pub fn summary(report: &RecoveryReport, startup_maintenance: bool) -> RecoveryResponse {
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
