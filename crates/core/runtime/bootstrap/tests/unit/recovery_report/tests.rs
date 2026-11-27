use super::*;
use codeagent_plugin_session_management::storage::{RecoveryReport, RecoveryState};
use serde_json::json;

#[test]
fn renderer_includes_only_bounded_global_problem_evidence() {
    let report = RecoveryReport {
        state: RecoveryState::RecoveryError,
        sessions_checked: 0,
        last_sequence_by_session: Vec::new(),
        last_snapshot_by_session: Vec::new(),
        recoverable_turns: Vec::new(),
        issues: (0..10)
            .map(|index| RecoveryIssue {
                code: if index == 0 {
                    "foreign_key_violation"
                } else {
                    "sqlite_integrity_failed"
                }
                .to_owned(),
                session_id: None,
                sequence: None,
                detail: "private database pathname and internal SQLite diagnostics".into(),
            })
            .collect(),
    };
    let evidence = RecoveryEvidence {
        report,
        unknown_side_effects: 0,
        unknown_side_effects_by_session: Vec::new(),
    };
    let body = serde_json::to_value(project(&evidence, false)).unwrap();
    assert_eq!(body["issues"], 10);
    assert_eq!(body["global_issues_truncated"], true);
    let issues = body["global_issues"].as_array().unwrap();
    assert_eq!(issues.len(), 8);
    assert_eq!(
        issues[0],
        json!({"code":"foreign_key_violation","sequence":null})
    );
    assert!(!body.to_string().contains("private database pathname"));
}
