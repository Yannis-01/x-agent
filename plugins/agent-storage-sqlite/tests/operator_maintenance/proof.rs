//! 外部只读命令必须读取 WAL 并验证同一事务内的完整维护证据。

use super::*;

#[test]
fn read_only_proof_verifies_the_latest_committed_wal_and_stops_after_exit() {
    let data = tempfile::tempdir().unwrap();
    let path = data.path().join("main.sqlite");
    assert!(SqliteStore::read_operator_maintenance_proof(&path).is_err());
    assert!(!path.exists());
    let store = SqliteStore::open(&path).unwrap();
    let observer = Connection::open(&path).unwrap();
    observer
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE); BEGIN;")
        .unwrap();
    let initial: String = observer
        .query_row("SELECT phase FROM operator_maintenance_state", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(initial, "ready");
    assert!(SqliteStore::read_operator_maintenance_proof(&path).is_err());
    let entering = store.begin_operator_maintenance(entry()).unwrap();
    assert!(store.operator_maintenance_proof().is_err());
    assert!(SqliteStore::read_operator_maintenance_proof(&path).is_err());
    store
        .complete_operator_maintenance(entering.revision)
        .unwrap();
    let proof = store.operator_maintenance_proof().unwrap();
    assert_eq!(proof.revision, entering.revision);
    assert_eq!(proof.digest.len(), 64);
    assert_eq!(
        SqliteStore::read_operator_maintenance_proof(&path).unwrap(),
        proof
    );
    // 读事务固定旧页。只复制主文件会落在 Ready，必须拒绝离线维护操作。
    let main_only = data.path().join("old.sqlite");
    std::fs::copy(&path, &main_only).unwrap();
    assert!(SqliteStore::read_operator_maintenance_proof(main_only).is_err());
    observer.execute_batch("ROLLBACK").unwrap();

    store
        .begin_operator_maintenance(OperatorMaintenanceCommand {
            request_id: "exit",
            idempotency_key: "exit",
            expected_revision: proof.revision,
            action: Exit,
            token_digest: OTHER_DIGEST,
        })
        .unwrap();
    assert!(store.operator_maintenance_proof().is_err());
    assert!(SqliteStore::read_operator_maintenance_proof(path).is_err());
}

#[test]
fn missing_and_mismatched_audit_or_critical_schema_rejects_proof() {
    for corruption in [
        "DELETE FROM audit_records WHERE action='maintenance.enter' AND decision='confirmed'",
        "DELETE FROM audit_records WHERE action='maintenance.enter' AND decision='completed'",
        "UPDATE audit_records SET resource='wrong' WHERE action='maintenance.enter'",
        "UPDATE operator_maintenance_commands SET token_digest=replace(token_digest,'a','b')",
        "DROP INDEX idx_turns_session_state",
    ] {
        let data = tempfile::tempdir().unwrap();
        let path = data.path().join("main.sqlite");
        let store = SqliteStore::open(&path).unwrap();
        let entering = store.begin_operator_maintenance(entry()).unwrap();
        store
            .complete_operator_maintenance(entering.revision)
            .unwrap();
        assert!(store.operator_maintenance_proof().is_ok());
        Connection::open(&path)
            .unwrap()
            .execute_batch(corruption)
            .unwrap();
        assert!(store.operator_maintenance_proof().is_err(), "{corruption}");
        assert!(
            SqliteStore::read_operator_maintenance_proof(&path).is_err(),
            "{corruption}"
        );
    }
}
