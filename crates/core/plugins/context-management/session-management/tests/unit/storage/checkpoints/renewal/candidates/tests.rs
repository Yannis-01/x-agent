//! 候选分页按照实际扫描位置继续。过滤不会打开额外检查点。

use super::super::ApprovalRenewalCommand;
use super::*;
use crate::storage::StorageError;
use crate::storage::{ApprovalBindingRecord, NewApprovalRequest, TurnVersion, TurnWrite};

const NOW: &str = "2026-11-22T00:00:00Z";

#[test]
fn empty_filtered_page_still_advances_past_the_scanned_turns() {
    let store = SqliteStore::open_in_memory().unwrap();
    store
        .create_workspace("w", "local-user", ".", "policy", NOW)
        .unwrap();
    for index in 0..=CANDIDATE_WINDOW {
        create_expired(&store, index);
    }
    let mut inspected = 0;
    let page = store
        .approval_renewal_candidates(None, |_, _| {
            inspected += 1;
            false
        })
        .unwrap();
    assert_eq!(inspected, CANDIDATE_WINDOW);
    assert!(page.candidates.is_empty());
    assert_eq!(page.next_after.as_deref(), Some("turn-15"));
    let remaining = store
        .approval_renewal_candidates(page.next_after.as_deref(), |_, _| true)
        .unwrap();
    assert_eq!(remaining.candidates.len(), 1);
    assert_eq!(remaining.candidates[0].turn_id, "turn-16");
    assert_eq!(remaining.candidates[0].turn_state_version, 4);
    assert!(remaining.next_after.is_none());
}

fn create_expired(store: &SqliteStore, index: usize) {
    let session = format!("session-{index:02}");
    let branch = format!("branch-{index:02}");
    let turn = format!("turn-{index:02}");
    let approval = format!("approval-{index:02}");
    store.create_session(&session, "w", "c", NOW, NOW).unwrap();
    store
        .create_branch(&branch, &session, None, "genesis", "c", "{}", NOW)
        .unwrap();
    store
        .create_turn(
            &turn, &session, &branch, "input", "c", "{}", "{}", "{}", NOW,
        )
        .unwrap();
    store
        .with_connection(|db| {
            db.execute(
                "UPDATE turns SET state='Running',state_version=2 WHERE turn_id=?1",
                [&turn],
            )?;
            Ok(())
        })
        .unwrap();
    let transition = |before, after, version| TurnWrite {
        session_id: &session,
        turn_id: &turn,
        before: TurnVersion {
            state: before,
            version,
        },
        after: TurnVersion {
            state: after,
            version: version + 1,
        },
    };
    store
        .commit_approval_checkpoint_with_request(
            transition("Running", "WaitingApproval", 2),
            1,
            "fixture-verified-by-host",
            NewApprovalRequest {
                binding: ApprovalBindingRecord {
                    approval_id: &approval,
                    subject_id: "local-user",
                    session_id: &session,
                    turn_id: &turn,
                    binding_digest: "binding",
                },
                plugin_id: "text",
                parameter_digest: "parameter",
                risk: "high",
                policy_version: "policy",
                expires_at: 4_102_444_800,
                overview: None,
            },
        )
        .unwrap();
    let record = store.load_approval_checkpoint(&turn, 3).unwrap().unwrap();
    store
        .suspend_expired_approval(transition("WaitingApproval", "Suspended", 3), &record)
        .unwrap();
    store.with_connection(|db| {
        db.execute("UPDATE approval_requests SET expires_at='2000-01-01T00:00:00Z' WHERE approval_id=?1", [&approval])?;
        Ok(())
    }).unwrap();
}

#[test]
fn renewed_checkpoint_and_receipt_survive_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("renewal.sqlite");
    let store = SqliteStore::open(&path).unwrap();
    store
        .create_workspace("w", "local-user", ".", "policy", NOW)
        .unwrap();
    create_expired(&store, 0);
    let command = ApprovalRenewalCommand {
        previous_approval_id: "approval-00",
        request_id: "renewal-request",
        idempotency_key: "renewal-key",
        suspended_version: 4,
    };
    let previous = store
        .load_renewable_approval_checkpoint(&command)
        .unwrap()
        .unwrap();
    let renew = |store: &SqliteStore| {
        store.replace_expired_approval_checkpoint(
            &command,
            TurnWrite {
                session_id: "session-00",
                turn_id: "turn-00",
                before: TurnVersion {
                    state: "Suspended",
                    version: 4,
                },
                after: TurnVersion {
                    state: "WaitingApproval",
                    version: 5,
                },
            },
            &previous,
            "renewed-host-checkpoint",
            NewApprovalRequest {
                binding: ApprovalBindingRecord {
                    approval_id: "renewed-approval",
                    subject_id: "local-user",
                    session_id: "session-00",
                    turn_id: "turn-00",
                    binding_digest: "binding",
                },
                plugin_id: "text",
                parameter_digest: "parameter",
                risk: "high",
                policy_version: "policy",
                expires_at: 4_102_444_800,
                overview: None,
            },
        )
    };
    store
        .with_connection(|db| {
            db.execute_batch(
                "CREATE TRIGGER fail_renewal_receipt BEFORE INSERT ON approval_renewal_receipts
            BEGIN SELECT RAISE(ABORT, 'injected renewal receipt failure'); END;",
            )?;
            Ok(())
        })
        .unwrap();
    assert!(
        store
            .replace_expired_approval_checkpoint(
                &command,
                TurnWrite {
                    session_id: "session-00",
                    turn_id: "turn-00",
                    before: TurnVersion {
                        state: "Suspended",
                        version: 4
                    },
                    after: TurnVersion {
                        state: "WaitingApproval",
                        version: 5
                    },
                },
                &previous,
                "renewed-host-checkpoint",
                NewApprovalRequest {
                    binding: ApprovalBindingRecord {
                        approval_id: "renewed-approval",
                        subject_id: "local-user",
                        session_id: "session-00",
                        turn_id: "turn-00",
                        binding_digest: "binding",
                    },
                    plugin_id: "text",
                    parameter_digest: "parameter",
                    risk: "high",
                    policy_version: "policy",
                    expires_at: 4_102_444_800,
                    overview: None,
                },
            )
            .is_err()
    );
    drop(store);

    let store = SqliteStore::open(&path).unwrap();
    let restored = store
        .load_renewable_approval_checkpoint(&command)
        .unwrap()
        .unwrap();
    assert_eq!(restored.checkpoint_id, previous.checkpoint_id);
    assert_eq!(restored.sealed_json, previous.sealed_json);
    assert_eq!(restored.waiting_version, previous.waiting_version);
    assert!(store.replay_approval_renewal(&command).unwrap().is_none());
    store
        .with_connection(|db| {
            db.execute_batch("DROP TRIGGER fail_renewal_receipt")?;
            Ok(())
        })
        .unwrap();
    renew(&store).unwrap();
    drop(store);

    let reopened = SqliteStore::open(&path).unwrap();
    let receipt = reopened.replay_approval_renewal(&command).unwrap().unwrap();
    assert_eq!(receipt.approval_id, "renewed-approval");
    assert_eq!(receipt.turn_id, "turn-00");
    assert_eq!(receipt.turn_state_version, 5);
    let checkpoint = reopened
        .load_approval_checkpoint("turn-00", 5)
        .unwrap()
        .unwrap();
    assert_eq!(checkpoint.sealed_json, "renewed-host-checkpoint");
    assert!(
        reopened
            .load_renewable_approval_checkpoint(&command)
            .unwrap()
            .is_none()
    );
    let different = ApprovalRenewalCommand {
        idempotency_key: "different",
        ..command
    };
    assert!(matches!(
        reopened.replay_approval_renewal(&different),
        Err(StorageError::DuplicateIdempotency)
    ));
}
