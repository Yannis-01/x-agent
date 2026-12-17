use super::{SessionStartGate, inject_subagent_identity};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

#[tokio::test]
async fn wait_blocks_until_the_session_start_completes() {
    let gate = Arc::new(SessionStartGate::default());
    let done = gate.begin("s-1");
    let waiter = gate.clone();
    let handle = tokio::spawn(async move {
        waiter.wait("s-1", Duration::from_secs(2)).await;
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !handle.is_finished(),
        "first input must wait for SessionStart"
    );
    done.send(true).unwrap();
    handle.await.unwrap();
}

#[tokio::test]
async fn wait_without_a_pending_start_returns_immediately() {
    let gate = Arc::new(SessionStartGate::default());
    let started = tokio::time::Instant::now();
    gate.wait("s-1", Duration::from_secs(2)).await;
    assert!(started.elapsed() < Duration::from_millis(500));
}

#[tokio::test]
async fn wait_times_out_instead_of_hanging_the_loop() {
    let gate = Arc::new(SessionStartGate::default());
    let _done = gate.begin("s-1");
    let started = tokio::time::Instant::now();
    gate.wait("s-1", Duration::from_millis(100)).await;
    assert!(started.elapsed() >= Duration::from_millis(100));
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn subagent_identity_fields_use_the_legacy_vocabulary() {
    let mut input = json!({});
    inject_subagent_identity(&mut input, true);
    assert_eq!(input["is_subagent"], json!(true));
    assert_eq!(input["session_type"], json!("task"));

    inject_subagent_identity(&mut input, false);
    assert_eq!(input["is_subagent"], json!(false));
    assert_eq!(input["session_type"], json!("main"));
}
