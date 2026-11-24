//! 删除确认使用预览绑定的会话、请求和幂等键。

use super::*;
use axum::extract::Path;

#[tokio::test]
async fn session_deletion_keeps_the_two_requests_bound_and_validates_receipts() {
    let token = "ab".repeat(32);
    let expected_token = token.clone();
    let app = Router::new().route(
        "/api/v1/sessions/{session}/delete",
        post(move |Path(session): Path<String>, Json(payload): Json<serde_json::Value>| {
            let expected_token = expected_token.clone();
            async move {
                assert_eq!(payload["request_id"], "delete-request");
                assert_eq!(payload["idempotency_key"], "delete-key");
                assert_eq!(payload["state_version"], 4);
                if payload.get("confirmation_token").is_none() {
                    let owner = if session == "wrong-owner" { "foreign" } else { &session };
                    return Json(json!({
                        "session_id": owner,
                        "state": "confirmation_required",
                        "state_version": 4,
                        "confirmation_token": expected_token,
                        "expires_at_unix_seconds": 2_000_000_000_u64
                    }));
                }
                assert_eq!(payload["confirmation_token"], expected_token);
                let version = if session == "wrong-version" { 6 } else { 5 };
                Json(json!({"session_id": session, "state": "Deleted", "state_version": version}))
            }
        }),
    );
    let (address, task) = listen(app).await;
    let client = Client::connect(address, None).await.unwrap();
    let command = SessionLifecycleCommand {
        request_id: "delete-request".into(),
        idempotency_key: "delete-key".into(),
        state_version: 4,
    };
    assert!(matches!(
        client
            .prepare_session_delete(&SessionId::from("wrong-owner"), &command)
            .await,
        Err(ClientError::Protocol(_))
    ));
    let challenge = client
        .prepare_session_delete(&SessionId::from(SESSION), &command)
        .await
        .unwrap();
    assert!(!format!("{challenge:?}").contains(&token));
    let receipt = client.confirm_session_delete(&challenge).await.unwrap();
    assert_eq!(receipt.session_id, SESSION);
    assert_eq!(receipt.state_version, 5);
    let challenge = client
        .prepare_session_delete(&SessionId::from("wrong-version"), &command)
        .await
        .unwrap();
    assert!(matches!(
        client.confirm_session_delete(&challenge).await,
        Err(ClientError::Protocol(_))
    ));
    task.abort();
}
