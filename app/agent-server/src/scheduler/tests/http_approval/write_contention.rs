//! 用独立真实连接制造写锁争用，验证审批回执和后续工具仅提交一次。

use super::*;
use axum::body::to_bytes;

#[tokio::test]
async fn approval_decision_replays_after_sqlite_writer_releases_its_lock() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("approval-contention.sqlite");
    let mut state = setup_in_store(SqliteStore::open(&path).unwrap(), &["count"], None).await;
    state.auth_token = Some("trusted-approval".into());
    let provider = ApprovalProvider::default();
    let gate = ApprovalGate::default();
    let (stop, task) = launch(&state, provider.clone(), gate.clone());
    wait_state(&state, FIRST, TurnState::WaitingApproval).await;
    stop.send(true).unwrap();
    task.await.unwrap();
    let store = state.storage.as_ref().unwrap();
    let waiting = store.load_turn(FIRST).unwrap().unwrap().state_version;
    let writer = rusqlite::Connection::open(&path).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();

    let blocked =
        respond_result(&state, APPROVAL_ID, waiting, "trusted-approval", "approved").await;
    assert_eq!(blocked.status(), StatusCode::CONFLICT);
    let problem: serde_json::Value =
        serde_json::from_slice(&to_bytes(blocked.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(problem["code"], "conflict");
    assert_eq!(problem["retryable"], true);
    assert_eq!(
        store.load_turn(FIRST).unwrap().unwrap().state_version,
        waiting
    );
    assert_eq!(fact_count(store, "ApprovalResolved"), 0);
    assert_eq!(gate.0.load(Ordering::Acquire), 0);

    writer.execute_batch("ROLLBACK").unwrap();
    assert_eq!(
        respond(&state, waiting, "trusted-approval", "approved").await,
        StatusCode::ACCEPTED
    );
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    // 已明确提交的回执可在另一写锁持有期间读取，重放没有重新接纳决定。
    assert_eq!(
        respond(&state, waiting, "trusted-approval", "approved").await,
        StatusCode::ACCEPTED
    );
    writer.execute_batch("ROLLBACK").unwrap();
    assert_eq!(fact_count(store, "ApprovalResolved"), 1);
    assert_eq!(writer.query_row("SELECT count(*) FROM audit_records WHERE action='approval.respond' AND approval_id=?1", [APPROVAL_ID], |row| row.get::<_, u32>(0)).unwrap(), 1);

    let (stop, task) = launch(&state, provider.clone(), gate.clone());
    wait_state(&state, FIRST, TurnState::Completed).await;
    stop.send(true).unwrap();
    task.await.unwrap();
    assert_eq!(fact_count(store, "TurnApprovalResumed"), 1);
    assert_eq!(provider.calls.load(Ordering::Acquire), 2);
    assert_eq!(gate.0.load(Ordering::Acquire), 1);
}

fn fact_count(store: &SqliteStore, event_type: &str) -> usize {
    store
        .read_events("scheduled", 0, 100)
        .unwrap()
        .iter()
        .filter(|event| event.event_type == event_type)
        .count()
}
