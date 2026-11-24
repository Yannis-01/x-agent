//! 验证可信启动器使用简式审批命令，并核对续期回执。

use super::*;
use agent_client_sdk::{ApprovalOperator, ApprovalRenewal};
use axum::extract::Path;

const PREVIOUS: &str = "approval-turn-11111111111111111111111111111111";
const RENEWED: &str = "approval-turn-22222222222222222222222222222222";

#[tokio::test]
async fn native_approval_candidate_page_can_continue_after_an_empty_filtered_page() {
    use axum::http::{HeaderMap, Uri, header};
    let routes = Router::new().route(
        "/api/v1/approvals/renewal-candidates",
        get(|headers: HeaderMap, uri: Uri| async move {
            assert_eq!(headers[header::AUTHORIZATION], "Bearer launcher-fixture");
            assert!(!headers.contains_key(header::ORIGIN));
            match uri.query() {
                None => Json(json!({"candidates":[],"next_after":"turn cursor"})),
                Some("after=turn%20cursor") => Json(json!({"candidates":[
                    {"approval_id":PREVIOUS,"session_id":"s","turn_id":"turn-2","turn_state_version":4}
                ],"next_after":null})),
                Some("after=turn%20loop") => Json(json!({"candidates":[],"next_after":"turn loop"})),
                other => panic!("unexpected candidate query {other:?}"),
            }
        }),
    );
    let (address, task) = listen(routes).await;
    let client = ApprovalOperator::from_token(address, "launcher-fixture").unwrap();
    let first = client.renewal_candidates(None).await.unwrap();
    assert!(first.candidates.is_empty());
    let second = client
        .renewal_candidates(first.next_after.as_deref())
        .await
        .unwrap();
    assert_eq!(second.candidates.len(), 1);
    assert_eq!(second.candidates[0].approval_id, PREVIOUS);
    assert_eq!(second.candidates[0].turn_state_version, 4);
    assert!(second.next_after.is_none());
    for cursor in ["turn loop", "bad\ncontrol"] {
        assert!(matches!(
            client.renewal_candidates(Some(cursor)).await,
            Err(ClientError::Protocol(_))
        ));
    }
    task.abort();
}

#[tokio::test]
async fn owner_reads_only_current_session_pin_and_preserves_the_compact_decision() {
    use axum::http::{HeaderMap, StatusCode, header};
    let routes = Router::new()
        .route("/api/v1/sessions/{session}/approval", get(
            |Path(session): Path<String>, headers: HeaderMap| async move {
                assert_eq!(headers[header::AUTHORIZATION], "Bearer owner-token");
                if session == "none" { return Json(serde_json::Value::Null); }
                Json(json!({
                    "approval_id": RENEWED,
                    "session_id": "owned session", "turn_id": "turn-1", "turn_state_version": 5,
                    "expires_at": 4_102_444_800_u64, "plugin_id": "agent.tool", "plugin_version": "1.0.0",
                    "capability": "text", "action": "save_artifact", "risk": "high",
                    "permissions": ["artifact.write"], "parameter_digest": "a".repeat(64),
                }))
            },
        ))
        .route("/api/v1/approvals/{approval}/respond", post(
            |Path(approval): Path<String>, headers: HeaderMap, Json(body): Json<serde_json::Value>| async move {
                assert_eq!(headers[header::AUTHORIZATION], "Bearer owner-token");
                assert_eq!(approval, RENEWED);
                assert_eq!(body, json!({"approval_id":RENEWED,"request_id":"owner-r",
                    "idempotency_key":"owner-k","turn_state_version":5,"decision":"cancelled"}));
                (StatusCode::ACCEPTED, Json(json!({"approval_id": RENEWED, "state": "resolved"})))
            },
        ));
    let (address, task) = listen(routes).await;
    let client = Client::connect(address, Some("owner-token")).await.unwrap();
    let session = SessionId::from("owned session");
    let pin = client.pending_approval(&session).await.unwrap().unwrap();
    assert_eq!(pin.turn_id, "turn-1");
    assert_eq!(pin.plugin_version, "1.0.0");
    assert!(
        client
            .pending_approval(&SessionId::from("none"))
            .await
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        client.pending_approval(&SessionId::from("foreign")).await,
        Err(ClientError::Protocol(_))
    ));
    let mut decision = ApprovalDecision {
        approval_id: RENEWED.into(),
        request_id: "owner-r".into(),
        idempotency_key: "owner-k".into(),
        turn_state_version: 6,
        decision: ApprovalDecisionKind::Cancelled,
    };
    assert!(matches!(
        client.respond_pending_approval(&pin, &decision).await,
        Err(ClientError::Protocol(_))
    ));
    decision.turn_state_version = 5;
    for _ in 0..2 {
        let receipt = client
            .respond_pending_approval(&pin, &decision)
            .await
            .unwrap();
        assert_eq!(receipt.state, "resolved");
    }
    task.abort();
}

#[tokio::test]
async fn runtime_approval_uses_compact_commands_and_checks_returned_turn() {
    let routes = Router::new()
        .route("/api/v1/approvals/{approval}/renew", post(
            |Path(approval): Path<String>, Json(body): Json<serde_json::Value>| async move {
                assert_eq!(approval, PREVIOUS);
                assert_eq!(body, json!({"request_id":"renew-r","idempotency_key":"renew-k","turn_state_version":4}));
                Json(json!({"approval_id": RENEWED, "turn_id": "turn-1", "turn_state_version": 5}))
            },
        ))
        .route("/api/v1/approvals/{approval}/respond", post(
            |Path(approval): Path<String>, Json(body): Json<serde_json::Value>| async move {
                assert_eq!(approval, RENEWED);
                assert_eq!(body, json!({"approval_id":RENEWED,"request_id":"respond-r",
                    "idempotency_key":"respond-k","turn_state_version":5,"decision":"denied"}));
                Json(json!({"approval_id": RENEWED, "state": "resolved"}))
            },
        ));
    let (address, task) = listen(routes).await;
    let client = ApprovalOperator::from_token(address, "launcher-fixture").unwrap();
    let mut renewal = ApprovalRenewal {
        previous_approval_id: PREVIOUS.into(),
        turn_id: "not-the-original-turn".into(),
        request_id: "renew-r".into(),
        idempotency_key: "renew-k".into(),
        turn_state_version: 4,
    };
    assert!(matches!(
        client.renew_approval(&renewal).await,
        Err(ClientError::Protocol(_))
    ));
    renewal.turn_id = "turn-1".into();
    let receipt = client.renew_approval(&renewal).await.unwrap();
    assert_eq!(receipt.approval_id, RENEWED);
    assert_eq!(receipt.turn_state_version, 5);
    let receipt = client
        .respond(&ApprovalDecision {
            approval_id: RENEWED.into(),
            request_id: "respond-r".into(),
            idempotency_key: "respond-k".into(),
            decision: ApprovalDecisionKind::Denied,
            turn_state_version: 5,
        })
        .await
        .unwrap();
    assert_eq!(receipt.state, "resolved");
    task.abort();
}
