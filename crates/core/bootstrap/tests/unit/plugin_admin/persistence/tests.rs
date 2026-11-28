use super::*;
use crate::plugin_admin::{Action, confirmation::token_digest};
use axum::body::to_bytes;
use codeagent_plugin_session_management::storage::PluginAdminAdmission;

#[tokio::test]
async fn only_the_original_device_can_replay_an_applied_receipt_after_restart() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("codeagent.sqlite");
    let store = SqliteStore::open(&path).unwrap();
    let mut command = Command {
        actor: "device:original".into(),
        action: Action::Upgrade,
        plugin_id: "worker.text".into(),
        request_id: "request".into(),
        idempotency_key: "key".into(),
        expected_revision: 3,
        target_version: "2.0.0".into(),
        package_sha256: "ab".repeat(32),
    };
    let token = "98".repeat(32);
    let digest = token_digest(&command.actor, &token);
    let hex = hex::encode(digest);
    assert_eq!(
        store
            .begin_plugin_admin(intent(&command, &hex), || true)
            .unwrap(),
        PluginAdminAdmission::New
    );
    let receipt = json!({
        "state":"applied", "action":"upgrade", "plugin_id":"worker.text", "revision":4,
        "target_version":"2.0.0", "package_sha256":command.package_sha256,
        "active_version":"2.0.0", "active_package_sha256":command.package_sha256,
        "previous_version":null, "previous_package_sha256":null,
    });
    store
        .commit_plugin_admin(intent(&command, &hex), &receipt.to_string(), 4)
        .unwrap();
    drop(store);
    let reopened = SqliteStore::open(path).unwrap();
    // 重放不依赖内存挑战、候选进程或当前版本。路由变更不能执行第二次。
    let replay = confirm(
        reopened.clone(),
        None,
        command.clone(),
        digest,
        Ok(None),
        None,
    )
    .await
    .unwrap();
    assert_eq!(replay.status(), StatusCode::ACCEPTED);
    let replay = to_bytes(replay.into_body(), 2048).await.unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&replay).unwrap(),
        receipt
    );

    command.actor = "device:other".into();
    let wrong_device = token_digest(&command.actor, &token);
    assert!(matches!(
        confirm(reopened, None, command, wrong_device, Ok(None), None).await,
        Err(Failure::Conflict)
    ));
}

#[tokio::test]
async fn known_rejection_replays_as_terminal_and_does_not_block_a_new_command() {
    let directory = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(directory.path().join("codeagent.sqlite")).unwrap();
    let mut command = Command {
        action: Action::Upgrade,
        actor: "managed:operator".into(),
        plugin_id: "worker.text".into(),
        request_id: "request".into(),
        idempotency_key: "key".into(),
        expected_revision: 3,
        target_version: "2.0.0".into(),
        package_sha256: "ab".repeat(32),
    };
    let digest = token_digest(&command.actor, &"ab".repeat(32));
    let hex = hex::encode(digest);
    let input = intent(&command, &hex);
    assert_eq!(
        store.begin_plugin_admin(input, || true).unwrap(),
        PluginAdminAdmission::New
    );
    store.reject_plugin_admin(input, "unavailable").unwrap();

    let outcome = confirm(store.clone(), None, command.clone(), digest, Ok(None), None)
        .await
        .unwrap_err();
    let response = outcome.response(Some(&command.request_id));
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = to_bytes(response.into_body(), 2048).await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["retryable"], false);

    command.request_id = "next-request".into();
    command.idempotency_key = "next-key".into();
    assert_eq!(
        store
            .begin_plugin_admin(intent(&command, &hex), || true)
            .unwrap(),
        PluginAdminAdmission::New
    );
}
