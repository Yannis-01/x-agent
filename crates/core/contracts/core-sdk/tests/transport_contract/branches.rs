//! 验证分支回执绑定和可选字段的请求形状。

use super::{SESSION, listen};
use axum::{Json, Router, routing::post};
use core_contracts::{ModelRef, SessionId, SubmitTurn};
use core_sdk::{Client, ClientError, CreateBranch, SessionBranch};
use serde_json::{Value, json};

#[tokio::test]
async fn branch_creation_rejects_a_mismatched_receipt_and_fork_without_parent() {
    let route = post(|Json(body): Json<Value>| async move {
        assert_eq!(
            body,
            json!({
                "branch_id": "new-branch",
                "parent_branch_id": "parent-branch",
                "fork_event_id": "fact:1",
            })
        );
        Json(json!({"session_id": SESSION, "branch_id": "other-branch"}))
    });
    let (address, task) =
        listen(Router::new().route("/api/v1/sessions/{id}/branches", route)).await;
    let client = Client::connect(address, None).await.unwrap();
    let id = SessionId::from(SESSION);
    let mut command = CreateBranch {
        branch_id: "new-branch".into(),
        parent_branch_id: Some("parent-branch".into()),
        fork_event_id: Some("fact:1".into()),
    };
    assert!(matches!(
        client.create_branch(&id, &command).await,
        Err(ClientError::Protocol(
            "branch receipt does not match the command"
        ))
    ));
    command.parent_branch_id = None;
    assert!(matches!(
        client.create_branch(&id, &command).await,
        Err(ClientError::Protocol("fork event requires a parent branch"))
    ));
    task.abort();
}

#[tokio::test]
async fn default_turn_omits_optional_fields_and_selected_turn_keeps_branch_model_and_capabilities()
{
    let route = post(|Json(body): Json<Value>| async move {
        assert_eq!(body["client_capabilities"], json!(["sse"]));
        if body["request_id"] == "default" {
            assert!(body.get("branch_id").is_none());
            assert!(body.get("model").is_none());
        } else {
            assert_eq!(body["branch_id"], "new-branch");
            assert_eq!(
                body["model"],
                json!({"provider_id":"gateway","model_id":"vendor/chat"})
            );
        }
        Json(json!({"turn_id": "turn", "state": "Queued", "state_version": 1}))
    });
    let (address, task) = listen(Router::new().route("/api/v1/sessions/{id}/turns", route)).await;
    let client = Client::connect(address, None).await.unwrap();
    let id = SessionId::from(SESSION);
    let mut command = SubmitTurn::new("default".into(), "key".into(), id.clone(), "输入".into());
    command.client_capabilities.push("sse".into());
    client.submit_turn(&command).await.unwrap();
    command.request_id = "selected".into();
    command.model = Some(ModelRef {
        provider_id: "gateway".into(),
        model_id: "vendor/chat".into(),
    });
    client
        .submit_turn_in_branch(
            &command,
            &SessionBranch {
                session_id: id,
                branch_id: "new-branch".into(),
            },
        )
        .await
        .unwrap();
    task.abort();
}
