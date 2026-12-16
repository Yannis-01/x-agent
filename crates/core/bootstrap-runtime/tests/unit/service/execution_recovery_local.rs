use agent_runtime_contracts::services::execution_and_scheduling::RecoveryError as Error;

#[tokio::test]
async fn retired_dispatch_journal_cannot_keep_the_owner_lock_or_admit_effects() {
    let dir = tempfile::tempdir().unwrap();
    let service = crate::LocalService::open(dir.path(), "127.0.0.1:0".parse().unwrap(), "launcher")
        .await
        .unwrap();
    let journal = service.state.host.execution_recovery.clone().unwrap();
    assert!(crate::service::lock_data_dir(dir.path()).is_err());
    service.serve_until(async {}).await.unwrap();
    assert_eq!(journal.work_item("stale"), Err(Error::StaleAttempt));
    let _next = crate::service::lock_data_dir(dir.path()).unwrap();
    assert!(!journal.admit_effect("stale", "run", "call", "Read", &serde_json::json!({})));
}
