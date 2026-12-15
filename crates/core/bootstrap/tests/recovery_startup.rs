use codeagent_plugin_session_management::storage::{SessionRecovery, SqliteStore};
use core_bootstrap::{AssembleError, AssemblyRequest, ShutdownReason, assemble};
use rusqlite::Connection;
use sha2::{Digest, Sha256};
use std::time::Duration;
use tokio::time::timeout;

const DEADLINE: Duration = Duration::from_secs(120);
const NOW: &str = "2026-12-14T00:00:00Z";

fn persisted_state(db: &Connection) -> (String, i64, i64) {
    db.query_row(
        "SELECT state, state_version,
                (SELECT count(*) FROM audit_records
                 WHERE session_id='damaged' AND action='session.recovery.quarantine')
         FROM sessions WHERE session_id='damaged'",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )
    .unwrap()
}

#[tokio::test]
async fn quarantine_write_failure_blocks_readiness_and_reopen_retries_once() {
    let directory = tempfile::tempdir().unwrap();
    let data_dir = directory.path().canonicalize().unwrap();
    std::fs::create_dir(data_dir.join("db")).unwrap();
    let database = data_dir.join("db/codeagent.sqlite");
    let store = SqliteStore::open(&database).unwrap();
    store.create_workspace("w", "u", ".", "p", NOW).unwrap();
    store
        .create_session("damaged", "w", "c", "2027-02-20T00:00:00Z", NOW)
        .unwrap();
    store
        .append_event(
            "damaged-event",
            "damaged",
            None,
            "TurnCompleted",
            1,
            Some("{}"),
            &format!("{:x}", Sha256::digest(b"{}")),
            None,
            NOW,
        )
        .unwrap();
    drop(store);

    let db = Connection::open(&database).unwrap();
    let before = persisted_state(&db);
    db.execute_batch(
        "UPDATE events SET payload_json='{\"changed\":true}' WHERE event_id='damaged-event';
         CREATE TRIGGER fail_quarantine_audit BEFORE INSERT ON audit_records
         WHEN NEW.action = 'session.recovery.quarantine'
         BEGIN SELECT RAISE(ABORT, 'injected quarantine audit failure'); END;",
    )
    .unwrap();
    drop(db);

    let request = |address| AssemblyRequest::new(&data_dir, address, "local-test-token");
    let mut first = request("127.0.0.1:0".parse().unwrap());
    let routes = first.observe_route_inventory();
    let result = timeout(DEADLINE, assemble(first)).await.unwrap();
    let Err(AssembleError::Open(error)) = result else {
        panic!("quarantine transaction failure must abort startup during open");
    };
    assert!(
        error
            .to_string()
            .contains("injected quarantine audit failure"),
        "{error}"
    );
    assert!(timeout(DEADLINE, routes).await.unwrap().is_err());

    let db = Connection::open(&database).unwrap();
    assert_eq!(persisted_state(&db), before);
    db.execute_batch("DROP TRIGGER fail_quarantine_audit;")
        .unwrap();
    drop(db);
    let store = SqliteStore::open(&database).unwrap();
    assert!(store.session_recovery("damaged").unwrap().is_none());
    drop(store);

    let mut retry = request("127.0.0.1:0".parse().unwrap());
    let routes = retry.observe_route_inventory();
    let core = timeout(DEADLINE, assemble(retry)).await.unwrap().unwrap();
    timeout(DEADLINE, routes).await.unwrap().unwrap().unwrap();
    let address = core.local_addr().unwrap();
    timeout(DEADLINE, core.shutdown(ShutdownReason::Requested))
        .await
        .unwrap()
        .unwrap();

    let quarantined = || -> SessionRecovery {
        let store = SqliteStore::open(&database).unwrap();
        assert!(store.restore_turn_queue().unwrap().0.is_empty());
        store.session_recovery("damaged").unwrap().unwrap()
    };
    let first_quarantine = quarantined();
    assert_eq!(first_quarantine.state, "RecoveryError");
    assert_eq!(first_quarantine.issue_code, "event_payload_digest_mismatch");
    let core = timeout(DEADLINE, assemble(request(address)))
        .await
        .unwrap()
        .unwrap();
    timeout(DEADLINE, core.shutdown(ShutdownReason::Requested))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(quarantined(), first_quarantine);
    assert_eq!(
        persisted_state(&Connection::open(&database).unwrap()),
        ("RecoveryError".into(), before.1 + 1, 1)
    );
}
