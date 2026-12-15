//! 验证持久批准与等待检查点共用版本和事务。

use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn store() -> SqliteStore {
    seed_store(SqliteStore::open_in_memory().unwrap())
}

fn seed_store(store: SqliteStore) -> SqliteStore {
    let timestamp = "2026-11-22T00:00:00Z";
    store
        .create_workspace("w", "owner", ".", "p", timestamp)
        .unwrap();
    store
        .create_session("s", "w", "c", timestamp, timestamp)
        .unwrap();
    store
        .create_branch("b", "s", None, "genesis", "c", "{}", timestamp)
        .unwrap();
    store
        .create_turn("t", "s", "b", "input", "c", "{}", "{}", "{}", timestamp)
        .unwrap();
    store
        .with_connection(|connection| {
            connection.execute(
                "UPDATE turns SET state = 'Running', state_version = 2 WHERE turn_id = 't'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    store
}

fn transition(before: &'static str, after: &'static str, version: i64) -> TurnWrite<'static> {
    TurnWrite {
        turn_id: "t",
        session_id: "s",
        before: TurnVersion {
            state: before,
            version,
        },
        after: TurnVersion {
            state: after,
            version: version + 1,
        },
    }
}

fn binding(id: &str) -> ApprovalBindingRecord<'_> {
    ApprovalBindingRecord {
        approval_id: id,
        subject_id: "owner",
        session_id: "s",
        turn_id: "t",
        binding_digest: "binding",
    }
}

fn request(id: &str) -> NewApprovalRequest<'_> {
    NewApprovalRequest {
        binding: binding(id),
        plugin_id: "text",
        parameter_digest: "parameter",
        risk: "high",
        policy_version: "policy",
        expires_at: now() + 120,
        overview: None,
    }
}

fn decide(store: &SqliteStore, id: &str, decision: &str) {
    store
        .commit_http_approval(ApprovalDecisionRecord {
            binding: binding(id),
            request_id: "decision",
            idempotency_key: "decision-key",
            decision_digest: "decision-digest",
            decision,
            turn_state_version: 3,
            now: now(),
        })
        .unwrap();
}

fn wait(store: &SqliteStore, id: &str) {
    store
        .commit_approval_checkpoint_with_request(
            transition("Running", "WaitingApproval", 2),
            1,
            "verified-elsewhere",
            request(id),
        )
        .unwrap();
}

fn waiting(store: &SqliteStore) -> StoredApprovalCheckpoint {
    store.load_approval_checkpoint("t", 3).unwrap().unwrap()
}

#[test]
fn linked_approval_issue_rolls_back_the_checkpoint_when_its_fact_fails() {
    let store = store();
    store
        .with_connection(|connection| {
            connection.execute_batch(
                "CREATE TRIGGER refuse_approval BEFORE INSERT ON events
             WHEN NEW.event_type = 'ApprovalRequested'
             BEGIN SELECT RAISE(ABORT, 'injected issue failure'); END;",
            )?;
            Ok(())
        })
        .unwrap();
    assert!(
        store
            .commit_approval_checkpoint_with_request(
                transition("Running", "WaitingApproval", 2),
                1,
                "verified-elsewhere",
                request("auth"),
            )
            .is_err()
    );
    assert_eq!(store.load_turn("t").unwrap().unwrap().state, "Running");
    assert!(store.read_events("s", 0, 20).unwrap().is_empty());
    store
        .with_connection(|connection| {
            for table in [
                "checkpoints",
                "approval_requests",
                "checkpoint_approval_links",
            ] {
                let count: i64 =
                    connection.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                        row.get(0)
                    })?;
                assert_eq!(count, 0, "{table}");
            }
            Ok(())
        })
        .unwrap();
}

#[test]
fn linked_checkpoint_consumes_only_its_own_fresh_approved_receipt_once() {
    let store = store();
    wait(&store, "auth");
    let record = waiting(&store);
    let resume = transition("WaitingApproval", "Running", 3);
    assert!(store.consume_approval_checkpoint(resume, &record).is_err());
    assert!(
        store
            .consume_approved_checkpoint(resume, &record, &binding("auth"), now())
            .is_err()
    );
    store.record_http_approval(request("unrelated")).unwrap();
    decide(&store, "unrelated", "approved");
    assert!(
        store
            .consume_approved_checkpoint(resume, &record, &binding("unrelated"), now())
            .is_err()
    );
    decide(&store, "auth", "approved");
    assert!(
        store
            .consume_approved_checkpoint(
                resume,
                &record,
                &ApprovalBindingRecord {
                    binding_digest: "different policy",
                    ..binding("auth")
                },
                now()
            )
            .is_err()
    );
    assert!(
        store
            .consume_approved_checkpoint(resume, &record, &binding("auth"), now() + 121)
            .is_err()
    );
    assert_eq!(
        store.load_turn("t").unwrap().unwrap().state,
        "WaitingApproval"
    );
    store
        .consume_approved_checkpoint(resume, &record, &binding("auth"), now())
        .unwrap();
    assert!(
        store
            .consume_approved_checkpoint(resume, &record, &binding("auth"), now())
            .is_err()
    );
    assert_eq!(
        store
            .read_events("s", 0, 20)
            .unwrap()
            .iter()
            .filter(|item| item.event_type == "TurnApprovalResumed")
            .count(),
        1
    );
}

#[test]
fn consumed_approval_is_rechecked_before_the_external_intent_is_written() {
    let store = store();
    let parameter_digest = "a".repeat(64);
    store
        .commit_approval_checkpoint_with_request(
            transition("Running", "WaitingApproval", 2),
            1,
            "verified-elsewhere",
            NewApprovalRequest {
                parameter_digest: &parameter_digest,
                ..request("auth")
            },
        )
        .unwrap();
    decide(&store, "auth", "approved");
    store
        .consume_approved_checkpoint(
            transition("WaitingApproval", "Running", 3),
            &waiting(&store),
            &binding("auth"),
            now(),
        )
        .unwrap();
    let intent = ExternalInvocationIntent {
        invocation_id: "authorized-write",
        turn_id: "t",
        session_id: "s",
        turn_state_version: 4,
        kind: ExternalInvocationKind::Tool,
        plugin_id: "text",
        plugin_version: "1.0.0",
        idempotency_key: "auth",
        request_digest: &parameter_digest,
        budget_snapshot_json: "{}",
    };
    assert!(matches!(
        store.record_authorized_external_invocation(intent, &binding("auth"), now() + 121),
        Err(StorageError::TurnConflict)
    ));
    let changed_policy = ApprovalBindingRecord {
        binding_digest: "revoked-scope",
        ..binding("auth")
    };
    assert!(matches!(
        store.record_authorized_external_invocation(intent, &changed_policy, now()),
        Err(StorageError::TurnConflict)
    ));
    assert!(!store.pending_external_invocation("t", 4).unwrap());
    assert!(
        store
            .read_events("s", 0, 20)
            .unwrap()
            .iter()
            .all(|event| event.event_type != "InvocationStarted")
    );
    assert_eq!(
        store
            .record_authorized_external_invocation(intent, &binding("auth"), now())
            .unwrap(),
        InvocationAdmission::Committed,
    );
}

#[test]
fn targeted_external_intent_requires_the_exact_approved_package_and_action() {
    use crate::storage::{ApprovalOverview, ExternalInvocationTarget};
    use sha2::{Digest, Sha256};

    let store = store();
    let request_digest = "a".repeat(64);
    let package_digest = "b".repeat(64);
    let policy_version = format!("executor.save_note.v1:{package_digest}");
    let target = ExternalInvocationTarget {
        package_digest: &package_digest,
        capability: "executor.save_note",
        action: "save_note",
    };
    store
        .commit_approval_checkpoint_with_request(
            transition("Running", "WaitingApproval", 2),
            1,
            "verified-elsewhere",
            NewApprovalRequest {
                parameter_digest: &request_digest,
                policy_version: &policy_version,
                overview: Some(ApprovalOverview {
                    plugin_version: "1.0.0",
                    capability: target.capability,
                    action: target.action,
                    permissions: &Default::default(),
                }),
                ..request("worker-auth")
            },
        )
        .unwrap();
    decide(&store, "worker-auth", "approved");
    store
        .consume_approved_checkpoint(
            transition("WaitingApproval", "Running", 3),
            &waiting(&store),
            &binding("worker-auth"),
            now(),
        )
        .unwrap();
    let invocation_id = format!("{:x}", Sha256::digest(b"worker-auth"));
    let intent = ExternalInvocationIntent {
        invocation_id: &invocation_id,
        turn_id: "t",
        session_id: "s",
        turn_state_version: 4,
        kind: ExternalInvocationKind::Executor,
        plugin_id: "text",
        plugin_version: "1.0.0",
        idempotency_key: "worker-auth",
        request_digest: &request_digest,
        budget_snapshot_json: "{}",
    };
    let admit = |intent, target| {
        store.record_authorized_targeted_external_invocation(
            intent,
            &binding("worker-auth"),
            now(),
            target,
        )
    };
    let other_package = "d".repeat(64);
    assert!(
        admit(
            intent,
            ExternalInvocationTarget {
                package_digest: &other_package,
                ..target
            }
        )
        .is_err()
    );
    assert!(
        admit(
            ExternalInvocationIntent {
                invocation_id: &other_package,
                ..intent
            },
            target
        )
        .is_err()
    );
    assert!(
        admit(
            intent,
            ExternalInvocationTarget {
                action: "other",
                ..target
            }
        )
        .is_err()
    );
    assert!(
        admit(
            ExternalInvocationIntent {
                plugin_version: "1.0.1",
                ..intent
            },
            target
        )
        .is_err()
    );
    assert!(!store.pending_external_invocation("t", 4).unwrap());
    assert_eq!(
        admit(intent, target).unwrap(),
        InvocationAdmission::Committed
    );
}

#[test]
fn denied_or_cancelled_turn_cannot_consume_a_linked_checkpoint() {
    let denied = store();
    wait(&denied, "deny");
    decide(&denied, "deny", "denied");
    assert!(
        denied
            .consume_approved_checkpoint(
                transition("WaitingApproval", "Running", 3),
                &waiting(&denied),
                &binding("deny"),
                now(),
            )
            .is_err()
    );

    let cancelled = store();
    wait(&cancelled, "approve");
    decide(&cancelled, "approve", "approved");
    let stale = waiting(&cancelled);
    cancelled
        .commit_turn_control(
            &TurnControl {
                turn_id: "t",
                request_id: "cancel",
                idempotency_key: "cancel-key",
                command: "cancel",
                reason: Some("cancel requested"),
                expected_version: 3,
            },
            transition("WaitingApproval", "Cancelled", 3),
            None,
        )
        .unwrap();
    assert!(
        cancelled
            .consume_approved_checkpoint(
                transition("WaitingApproval", "Running", 3),
                &stale,
                &binding("approve"),
                now(),
            )
            .is_err()
    );
    assert_eq!(
        cancelled.load_turn("t").unwrap().unwrap().state,
        "Cancelled"
    );
}

#[test]
fn a_stale_expiry_cannot_override_a_committed_negative_approval_decision() {
    use crate::storage::LinkedApprovalState::{Cancelled, Denied, Expired};

    for (decision, disposition, fact) in [
        ("denied", Denied, "TurnApprovalDenied"),
        ("cancelled", Cancelled, "TurnApprovalCancelled"),
    ] {
        let store = store();
        wait(&store, "auth");
        let record = waiting(&store);
        decide(&store, "auth", decision);
        // 保留已提交的决定，模拟调度器在过期后提交先前观察到的过期结果。
        store
            .with_connection(|connection| {
                connection.execute(
                    "UPDATE approval_requests SET expires_at='2000-01-01T00:00:00Z'
                     WHERE approval_id='auth'",
                    [],
                )?;
                Ok(())
            })
            .unwrap();
        assert!(matches!(
            store.close_linked_approval_checkpoint(
                transition("WaitingApproval", "Suspended", 3),
                &record,
                &binding("auth"),
                Expired,
                None,
            ),
            Err(StorageError::TurnConflict)
        ));
        assert_eq!(waiting(&store).checkpoint_id, record.checkpoint_id);
        store
            .close_linked_approval_checkpoint(
                transition("WaitingApproval", "Cancelled", 3),
                &record,
                &binding("auth"),
                disposition,
                None,
            )
            .unwrap();
        let events = store.read_events("s", 0, 20).unwrap();
        assert!(events.iter().any(|event| event.event_type == fact));
        assert!(
            events
                .iter()
                .all(|event| event.event_type != "TurnApprovalExpired")
        );
    }
}

#[test]
fn linked_approval_remains_usable_when_the_resume_fact_rolls_back() {
    let store = store();
    wait(&store, "auth");
    decide(&store, "auth", "approved");
    let record = waiting(&store);
    let resume = transition("WaitingApproval", "Running", 3);
    store
        .with_connection(|connection| {
            connection.execute_batch(
                "CREATE TRIGGER refuse_resume BEFORE INSERT ON events
             WHEN NEW.event_type = 'TurnApprovalResumed'
             BEGIN SELECT RAISE(ABORT, 'injected resume failure'); END;",
            )?;
            Ok(())
        })
        .unwrap();
    assert!(
        store
            .consume_approved_checkpoint(resume, &record, &binding("auth"), now())
            .is_err()
    );
    assert_eq!(waiting(&store).checkpoint_id, record.checkpoint_id);
    assert!(store.consume_approval_checkpoint(resume, &record).is_err());
    store
        .with_connection(|connection| {
            connection.execute_batch("DROP TRIGGER refuse_resume")?;
            Ok(())
        })
        .unwrap();
    store
        .consume_approved_checkpoint(resume, &record, &binding("auth"), now())
        .unwrap();
    assert_eq!(store.load_turn("t").unwrap().unwrap().state, "Running");
}

#[test]
fn linked_approval_requires_its_committed_audit_record() {
    let store = store();
    wait(&store, "auth");
    decide(&store, "auth", "approved");
    store
        .with_connection(|connection| {
            connection.execute(
            "UPDATE audit_records SET details_digest = 'other-decision' WHERE approval_id = 'auth'",
            [],
        )?;
            Ok(())
        })
        .unwrap();
    assert!(
        store
            .consume_approved_checkpoint(
                transition("WaitingApproval", "Running", 3),
                &waiting(&store),
                &binding("auth"),
                now(),
            )
            .is_err()
    );
    assert_eq!(
        store.load_turn("t").unwrap().unwrap().state,
        "WaitingApproval"
    );
}

#[test]
fn persisted_approval_is_rediscovered_after_reopen_and_resumes_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("approvals.sqlite");
    let approval = "approval-turn-restart";
    {
        let store = seed_store(SqliteStore::open(&path).unwrap());
        wait(&store, approval);
        assert!(store.ready_runtime_approvals().unwrap().is_empty());
        decide(&store, approval, "approved");
    }
    let reopened = SqliteStore::open(&path).unwrap();
    let ready = reopened.ready_runtime_approvals().unwrap();
    assert_eq!(ready.len(), 1);
    assert_eq!(ready[0].turn_id, "t");
    assert_eq!(ready[0].waiting_version, 3);
    assert_eq!(
        ready[0].state,
        crate::storage::LinkedApprovalState::Approved
    );
    let checkpoint = waiting(&reopened);
    let resume = transition("WaitingApproval", "Running", ready[0].waiting_version);
    reopened
        .consume_approved_checkpoint(resume, &checkpoint, &binding(approval), now())
        .unwrap();
    assert!(reopened.ready_runtime_approvals().unwrap().is_empty());
    assert!(
        reopened
            .consume_approved_checkpoint(resume, &checkpoint, &binding(approval), now())
            .is_err()
    );
    assert_eq!(
        reopened
            .read_events("s", 0, 20)
            .unwrap()
            .iter()
            .filter(|event| event.event_type == "TurnApprovalResumed")
            .count(),
        1
    );
}
