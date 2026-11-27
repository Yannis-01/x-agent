//! 通知收件箱与确认不改变审批、Turn 或插件业务状态。

use codeagent_plugin_session_management::storage::{
    ApprovalBindingRecord, BackupNotice, NewApprovalRequest, OwnerNotificationAck, SqliteStore,
    StorageError,
};
use rusqlite::Connection;

const OWNER: &str = "local-user";
const AT: &str = "2026-11-23T00:00:00Z";

#[test]
fn pending_failure_is_owner_scoped_and_ack_replays_without_changing_the_turn() {
    let (_temporary, store, raw) = fixture();
    append(&store, "finished", "TurnCompleted").unwrap();
    append(&store, "failure", "TurnFailed").unwrap();
    let page = store.list_owner_notifications(OWNER, None, 10).unwrap();
    assert_eq!(page.len(), 1);
    let notice = &page[0];
    assert_eq!(notice.event_id, "failure");
    assert_eq!(notice.category, "turn_failure");
    assert_eq!(notice.session_id.as_deref(), Some("s"));
    assert_eq!(notice.turn_id.as_deref(), Some("t"));
    assert_eq!(notice.resource_version, 3);
    assert!(
        store
            .list_owner_notifications("other", None, 10)
            .unwrap()
            .is_empty()
    );
    let command = OwnerNotificationAck {
        notification_id: &notice.notification_id,
        event_id: &notice.event_id,
        subject_id: OWNER,
        device_id: Some("d"),
        resource_version: 3,
        request_id: "request",
        idempotency_key: "key",
    };
    assert!(matches!(
        store.ack_owner_notification(OwnerNotificationAck {
            subject_id: "other",
            device_id: None,
            ..command
        }),
        Err(StorageError::NotFound(_))
    ));
    assert!(matches!(
        store.ack_owner_notification(OwnerNotificationAck {
            resource_version: 2,
            ..command
        }),
        Err(StorageError::Conflict(_))
    ));
    assert!(matches!(
        store.ack_owner_notification(OwnerNotificationAck {
            event_id: "another-event",
            ..command
        }),
        Err(StorageError::Conflict(_))
    ));
    let receipt = store.ack_owner_notification(command).unwrap();
    assert_eq!(receipt.state, "acknowledged");
    assert_eq!(
        store
            .ack_owner_notification(OwnerNotificationAck {
                request_id: "read-again",
                ..command
            })
            .unwrap(),
        receipt
    );
    assert!(
        store
            .list_owner_notifications(OWNER, None, 10)
            .unwrap()
            .is_empty()
    );
    let saved: (String, i64) = raw
        .query_row(
            "SELECT state,state_version FROM turns WHERE turn_id='t'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(saved, ("Failed".into(), 3));
    let count: u32 = raw.query_row(
        "SELECT count(*) FROM audit_records WHERE action='notification.acknowledge' AND device_id='d'",
        [], |row| row.get(0),
    ).unwrap();
    assert_eq!(count, 1);
}

#[test]
fn revoking_a_registered_device_publishes_a_redacted_security_notice_once() {
    let (_temporary, store, raw) = fixture();
    let now: i64 = raw
        .query_row("SELECT unixepoch('now')", [], |row| row.get(0))
        .unwrap();
    assert!(store.revoke_device_identity("d", now).unwrap());
    assert!(!store.revoke_device_identity("d", now).unwrap());
    let rows = store.list_owner_notifications(OWNER, None, 10).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].category, "security");
    assert_eq!(rows[0].title, "本机设备已撤销");
    assert_eq!(rows[0].resource_version, now);
    assert!(
        !serde_json::to_string(&rows[0])
            .unwrap()
            .contains("private-reference")
    );
    let count: u32 = raw.query_row(
        "SELECT count(*) FROM audit_records WHERE action='device.revoke' AND subject_id='local-user'",
        [], |row| row.get(0),
    ).unwrap();
    assert_eq!(count, 1);
}

#[test]
fn a_security_notice_needs_its_owners_committed_audit_to_show_revocation() {
    let (_temporary, store, raw) = fixture();
    let now: i64 = raw
        .query_row("SELECT unixepoch('now')", [], |row| row.get(0))
        .unwrap();
    assert!(store.revoke_device_identity("d", now).unwrap());
    // 标识前缀、分类和时间都不足以证明处置。审计必须属于同一主体。
    raw.execute(
        "UPDATE audit_records SET subject_id='other-owner' WHERE action='device.revoke'",
        [],
    )
    .unwrap();
    let rows = store.list_owner_notifications(OWNER, None, 10).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].title, "需要检查安全事件");
}

#[test]
fn recurring_backup_errors_are_one_notice_until_recovery() {
    let (_temporary, store, raw) = fixture();
    store
        .record_backup_notice(BackupNotice::Daily, true)
        .unwrap();
    store
        .record_backup_notice(BackupNotice::Daily, true)
        .unwrap();
    let first = store.list_owner_notifications(OWNER, None, 10).unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].category, "backup_failure");
    assert!(first[0].session_id.is_none());
    store
        .record_backup_notice(BackupNotice::Daily, false)
        .unwrap();
    assert!(
        store
            .list_owner_notifications(OWNER, None, 10)
            .unwrap()
            .is_empty()
    );
    store
        .record_backup_notice(BackupNotice::Daily, true)
        .unwrap();
    let second = store.list_owner_notifications(OWNER, None, 10).unwrap();
    assert_eq!(second.len(), 1);
    assert_ne!(second[0].event_id, first[0].event_id);
    let count: u32 = raw
        .query_row(
            "SELECT count(*) FROM audit_records WHERE action='backup.failed'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 2);
}

#[test]
fn approval_notice_disappears_when_its_waiting_version_is_replaced() {
    let (_temporary, store, raw) = fixture();
    let approval = format!("approval-turn-{}", "a".repeat(32));
    raw.execute_batch(
        "UPDATE turns SET state='WaitingApproval',checkpoint_id='cp' WHERE turn_id='t';
         INSERT INTO checkpoints VALUES('cp','t',1,'synthetic-sealed-json','{}','2026-11-23T00:00:00Z')",
    ).unwrap();
    let expires_at: u64 = raw
        .query_row("SELECT unixepoch('now')+3600", [], |row| row.get(0))
        .unwrap();
    store
        .record_http_approval(NewApprovalRequest {
            binding: ApprovalBindingRecord {
                approval_id: &approval,
                subject_id: OWNER,
                session_id: "s",
                turn_id: "t",
                binding_digest: "synthetic",
            },
            plugin_id: "plugin",
            parameter_digest: "private-bound-digest",
            risk: "high",
            policy_version: "policy",
            expires_at,
            overview: None,
        })
        .unwrap();
    raw.execute(
        "INSERT INTO checkpoint_approval_links VALUES('cp',?1)",
        [&approval],
    )
    .unwrap();
    let page = store.list_owner_notifications(OWNER, None, 10).unwrap();
    let notice = &page[0];
    assert_eq!(notice.category, "approval");
    assert!(
        !serde_json::to_string(notice)
            .unwrap()
            .contains("private-bound-digest")
    );
    raw.execute("UPDATE turns SET state_version=4", []).unwrap();
    assert!(
        store
            .list_owner_notifications(OWNER, None, 10)
            .unwrap()
            .is_empty()
    );
    let result = store.ack_owner_notification(OwnerNotificationAck {
        notification_id: &notice.notification_id,
        event_id: &notice.event_id,
        subject_id: OWNER,
        device_id: Some("d"),
        resource_version: 3,
        request_id: "stale",
        idempotency_key: "stale",
    });
    assert!(matches!(result, Err(StorageError::Conflict(_))));
    let approved: u32 = raw
        .query_row(
            "SELECT count(*) FROM approval_requests WHERE state='Approved'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(approved, 0);
}

#[test]
fn a_notification_failure_aborts_its_domain_event_transaction() {
    let (_temporary, store, raw) = fixture();
    raw.execute_batch(
        "CREATE TRIGGER reject_notification BEFORE INSERT ON notifications
        BEGIN SELECT RAISE(ABORT, 'synthetic failure'); END;",
    )
    .unwrap();
    assert!(append(&store, "failure", "TurnFailed").is_err());
    let events: u32 = raw
        .query_row(
            "SELECT count(*) FROM events WHERE event_id='failure'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(events, 0);
}

fn fixture() -> (tempfile::TempDir, SqliteStore, Connection) {
    let temporary = tempfile::tempdir().unwrap();
    let path = temporary.path().join("notices.db");
    let store = SqliteStore::open(&path).unwrap();
    store
        .create_workspace("w", OWNER, "resources/storage", "p", AT)
        .unwrap();
    store.create_session("s", "w", "p", AT, AT).unwrap();
    store
        .create_branch("b", "s", None, "genesis", "p", "{}", AT)
        .unwrap();
    store
        .create_turn("t", "s", "b", "m", "p", "{}", "{}", "{}", AT)
        .unwrap();
    let raw = Connection::open(&path).unwrap();
    raw.execute_batch(
        "UPDATE turns SET state='Failed', state_version=3;
        INSERT INTO devices(device_id,owner_id,keychain_reference,registered_at)
        VALUES('d','local-user','private-reference','2026-11-23T00:00:00Z');",
    )
    .unwrap();
    (temporary, store, raw)
}

fn append(store: &SqliteStore, event_id: &str, event_type: &str) -> Result<(), StorageError> {
    store
        .append_event(
            event_id,
            "s",
            Some("t"),
            event_type,
            1,
            None,
            "digest",
            None,
            AT,
        )
        .map(|_| ())
}
