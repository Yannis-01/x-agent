use super::*;

#[test]
fn clearing_a_generation_discards_all_pending_confirmations() {
    let confirmations = Confirmations::default();
    let command = Command {
        request_id: "r".into(),
        idempotency_key: "i".into(),
        expected_revision: 0,
        confirmation_token: None,
    };
    let (token, _) = confirmations.prepare(Action::Enter, &command).unwrap();
    let digest = hex::encode(Sha256::digest(token));
    assert!(
        confirmations
            .verify(Action::Enter, &command, &digest)
            .is_ok()
    );
    confirmations.clear();
    assert!(matches!(
        confirmations.verify(Action::Enter, &command, &digest),
        Err(Failure::Conflict)
    ));
}

#[tokio::test]
async fn retirement_drains_accepted_work_before_invalidating_an_unused_token() {
    use agent_runtime_activity::DetachedWrites;
    use std::{sync::Arc, time::Duration};

    let confirmations = Arc::new(Confirmations::default());
    let activity = DetachedWrites::default();
    let accepted = activity.admit().unwrap();
    let epoch = activity.body_epoch().unwrap();
    let command = Command {
        request_id: "unused".into(),
        idempotency_key: "unused".into(),
        expected_revision: 0,
        confirmation_token: None,
    };
    let (token, _) = confirmations.prepare(Action::Enter, &command).unwrap();
    let digest = hex::encode(Sha256::digest(token));
    let retired = confirmations.clone();
    let retired_activity = activity.clone();
    let retirement = tokio::spawn(async move { retired.retire(&retired_activity).await });
    tokio::time::timeout(Duration::from_secs(2), activity.wait_until_paused(epoch))
        .await
        .unwrap();
    assert!(!retirement.is_finished());
    assert!(
        confirmations
            .verify(Action::Enter, &command, &digest)
            .is_ok()
    );
    drop(accepted);
    retirement.await.unwrap();
    assert!(matches!(
        confirmations.verify(Action::Enter, &command, &digest),
        Err(Failure::Conflict)
    ));
}
