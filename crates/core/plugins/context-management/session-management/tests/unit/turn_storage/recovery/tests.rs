//! 恢复扫描摘要与持久状态名解析的纯逻辑测试。

use crate::storage::{RecoveryReport, RecoveryState, StorageError};
use crate::turn_storage::{restored_turn_state, summarize_recovery_scan};
use core_contracts::TurnState;

fn report(state: RecoveryState) -> RecoveryReport {
    RecoveryReport {
        state,
        sessions_checked: 2,
        last_sequence_by_session: Vec::new(),
        last_snapshot_by_session: Vec::new(),
        recoverable_turns: Vec::new(),
        issues: Vec::new(),
    }
}

#[test]
fn summarize_recovery_scan_reports_counts() {
    let summary = summarize_recovery_scan(report(RecoveryState::Ready)).unwrap();

    assert_eq!(summary.sessions_checked, 2);
    assert_eq!(summary.recoverable_turns, 0);
    assert_eq!(summary.issue_count, 0);
}

#[test]
fn summarize_recovery_scan_rejects_maintenance_state() {
    let error = summarize_recovery_scan(report(RecoveryState::RecoveryError)).unwrap_err();

    assert!(matches!(
        error,
        StorageError::Recovery(message) if message == "startup requires maintenance"
    ));
}

#[test]
fn restored_turn_state_accepts_only_application_states() {
    for (name, expected) in [
        ("Admitted", TurnState::Admitted),
        ("Running", TurnState::Running),
        ("WaitingApproval", TurnState::WaitingApproval),
        ("Suspended", TurnState::Suspended),
        ("Reconcile", TurnState::Reconcile),
        ("Completed", TurnState::Completed),
        ("Cancelled", TurnState::Cancelled),
        ("Failed", TurnState::Failed),
    ] {
        assert_eq!(restored_turn_state(name).unwrap(), expected);
    }

    for name in ["Created", "Committing", "Recovering", "Unknown"] {
        assert!(matches!(
            restored_turn_state(name),
            Err(StorageError::Recovery(message)) if message == "unknown restored Turn state"
        ));
    }
}
