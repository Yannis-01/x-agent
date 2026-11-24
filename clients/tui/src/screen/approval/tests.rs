//! 终端审批必须先显示当前绑定，并在回执丢失时重放原决定。

use super::*;
use axum::{
    Json, Router,
    extract::Path,
    http::{HeaderMap, StatusCode, header},
    routing::{get, post},
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

const FIRST: &str = "approval-turn-11111111111111111111111111111111";
const SECOND: &str = "approval-turn-22222222222222222222222222222222";

struct ApprovalFixture {
    detail: Value,
    decisions: Vec<Value>,
}

fn approval(id: &str, version: i64) -> Value {
    json!({"approval_id": id, "session_id": "my-session", "turn_id": "my-turn",
        "turn_state_version": version, "expires_at": 4_102_444_800_u64,
        "plugin_id": "sample.tool", "plugin_version": "1.0.0", "capability": "tool",
        "action": "save_artifact", "risk": "high", "permissions": ["artifact.write"],
        "parameter_digest": "a".repeat(64)})
}

async fn service(
    first_response: (StatusCode, Value),
    clear_pending: bool,
) -> (Client, Arc<Mutex<ApprovalFixture>>, JoinHandle<()>) {
    let model = Arc::new(Mutex::new(ApprovalFixture {
        detail: approval(FIRST, 3),
        decisions: vec![],
    }));
    let reading = model.clone();
    let writing = model.clone();
    let app = Router::new()
        .route(
            "/api/v1/capabilities",
            get(|| async {
                Json(json!({
                    "protocol_version": "codeagent.v1", "transports": ["sse"], "features": [],
                }))
            }),
        )
        .route(
            "/api/v1/sessions/my-session/approval",
            get(move |headers: HeaderMap| {
                let reading = reading.clone();
                async move {
                    assert_eq!(headers[header::AUTHORIZATION], "Bearer owner-token");
                    Json(reading.lock().unwrap().detail.clone())
                }
            }),
        )
        .route(
            "/api/v1/approvals/{id}/respond",
            post(
                move |Path(id): Path<String>, headers: HeaderMap, Json(input): Json<Value>| {
                    let writing = writing.clone();
                    let (status, problem) = first_response.clone();
                    async move {
                        assert_eq!(headers[header::AUTHORIZATION], "Bearer owner-token");
                        let mut model = writing.lock().unwrap();
                        let approval_id = input["approval_id"].clone();
                        assert_eq!(approval_id, id);
                        model.decisions.push(input);
                        if model.decisions.len() == 1 {
                            if clear_pending {
                                model.detail = Value::Null;
                            }
                            return (status, Json(problem));
                        }
                        (
                            StatusCode::ACCEPTED,
                            Json(json!({"approval_id": approval_id, "state": "resolved"})),
                        )
                    }
                },
            ),
        );
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = socket.local_addr().unwrap();
    let service = tokio::spawn(async move {
        axum::serve(socket, app).await.unwrap();
    });
    let client = Client::connect(address, Some("owner-token")).await.unwrap();
    (client, model, service)
}

#[tokio::test]
async fn checks_the_viewed_pin_and_retries_the_same_decision_even_after_a_lost_receipt() {
    let (client, model, service) = service(
        (
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"code": "unavailable", "retryable": true}),
        ),
        true,
    )
    .await;
    let mut screen = Screen::new("my-session".into(), Vec::new());
    assert!(
        screen
            .decide_approval(&client, ApprovalDecisionKind::Approved)
            .await
            .is_err()
    );
    screen.show_approval(&client).await.unwrap();
    model.lock().unwrap().detail = approval(SECOND, 5);
    assert!(
        screen
            .decide_approval(&client, ApprovalDecisionKind::Approved)
            .await
            .is_err()
    );
    assert!(model.lock().unwrap().decisions.is_empty());

    screen.show_approval(&client).await.unwrap();
    assert!(
        screen
            .decide_approval(&client, ApprovalDecisionKind::Denied)
            .await
            .is_err()
    );
    assert!(
        screen
            .decide_approval(&client, ApprovalDecisionKind::Cancelled)
            .await
            .is_err()
    );
    screen
        .decide_approval(&client, ApprovalDecisionKind::Denied)
        .await
        .unwrap();
    let decisions = &model.lock().unwrap().decisions;
    assert_eq!(decisions.len(), 2);
    assert_eq!(decisions[0], decisions[1]);
    assert_eq!(decisions[0]["approval_id"], SECOND);
    assert_eq!(decisions[0]["turn_state_version"], 5);
    assert_eq!(decisions[0]["decision"], "denied");
    let screen = String::from_utf8(screen.output).unwrap();
    assert!(screen.contains("sample.tool@1.0.0"));
    assert!(screen.contains("artifact.write"));
    assert!(screen.contains("审批决定已提交"));
    service.abort();
}

#[tokio::test]
async fn retryable_write_conflict_reuses_the_original_approval_json() {
    let (client, model, service) = service(
        (
            StatusCode::CONFLICT,
            json!({"code":"conflict", "retryable": true}),
        ),
        false,
    )
    .await;
    let mut screen = Screen::new("my-session".into(), Vec::new());
    screen.show_approval(&client).await.unwrap();
    let decision = ApprovalDecisionKind::Approved;
    assert!(screen.decide_approval(&client, decision).await.is_err());
    assert!(
        screen
            .decide_approval(&client, ApprovalDecisionKind::Denied)
            .await
            .is_err()
    );
    // 手动刷新同一个等待版本不能更换已经固定的决定或幂等键。
    screen.show_approval(&client).await.unwrap();
    screen.decide_approval(&client, decision).await.unwrap();
    let decisions = &model.lock().unwrap().decisions;
    assert_eq!(decisions.len(), 2);
    assert_eq!(decisions[0], decisions[1]);
    assert_eq!(decisions[0]["approval_id"], FIRST);
    assert_eq!(decisions[0]["turn_state_version"], 3);
    assert_eq!(decisions[0]["decision"], "approved");
    assert!(
        decisions[0]["request_id"]
            .as_str()
            .is_some_and(|value| !value.is_empty())
    );
    assert_eq!(decisions[0]["request_id"], decisions[0]["idempotency_key"]);
    service.abort();
}

#[tokio::test]
async fn explicit_terminal_503_blocks_same_and_alternative_decisions_until_refresh() {
    let (client, model, service) = service(
        (
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"code":"unavailable", "retryable": false}),
        ),
        true,
    )
    .await;
    let mut screen = Screen::new("my-session".into(), Vec::new());
    screen.show_approval(&client).await.unwrap();
    let decision = ApprovalDecisionKind::Approved;
    assert!(screen.decide_approval(&client, decision).await.is_err());
    assert!(screen.decide_approval(&client, decision).await.is_err());
    assert!(
        screen
            .decide_approval(&client, ApprovalDecisionKind::Denied)
            .await
            .is_err()
    );
    screen.show_approval(&client).await.unwrap();
    assert!(screen.decide_approval(&client, decision).await.is_err());
    assert_eq!(model.lock().unwrap().decisions.len(), 1);
    let output = std::str::from_utf8(&screen.output).unwrap();
    assert!(output.contains("审批结果待核对"));
    assert!(!output.contains("再次输入相同的审批命令"));
    model.lock().unwrap().detail = approval(SECOND, 5);
    screen.show_approval(&client).await.unwrap();
    screen
        .decide_approval(&client, ApprovalDecisionKind::Denied)
        .await
        .unwrap();
    let decisions = &model.lock().unwrap().decisions;
    assert_eq!(decisions.len(), 2);
    assert_eq!(decisions[1]["approval_id"], SECOND);
    assert_eq!(decisions[1]["turn_state_version"], 5);
    assert_ne!(
        decisions[0]["idempotency_key"],
        decisions[1]["idempotency_key"]
    );
    service.abort();
}

#[tokio::test]
async fn legacy_503_missing_retryability_can_replay_the_original_logical_request() {
    let (client, model, service) = service(
        (
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"code":"unavailable"}),
        ),
        true,
    )
    .await;
    let mut screen = Screen::new("my-session".into(), Vec::new());
    screen.show_approval(&client).await.unwrap();
    let decision = ApprovalDecisionKind::Approved;
    assert!(screen.decide_approval(&client, decision).await.is_err());
    screen.decide_approval(&client, decision).await.unwrap();
    let decisions = &model.lock().unwrap().decisions;
    assert_eq!(decisions.len(), 2);
    assert_eq!(decisions[0], decisions[1]);
    service.abort();
}
