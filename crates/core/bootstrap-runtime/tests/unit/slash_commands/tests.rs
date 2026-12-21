//! 组合根适配器把端口请求映射为 `execute_submit`，并保留接纳层的 HTTP 回答。

use super::*;
use skill_command_contracts::{UserTurnReceipt, UserTurnRequest, UserTurnSubject};

#[test]
fn admission_receipt_reads_the_turn_id() {
    let receipt = admission_receipt(
        axum::http::StatusCode::ACCEPTED,
        br#"{"turn_id":"turn-1","state":"Queued","state_version":0}"#,
    );
    assert!(matches!(
        receipt,
        UserTurnReceipt::Accepted {
            turn_id: Some(turn_id)
        } if turn_id == "turn-1"
    ));
}

#[test]
fn admission_receipt_keeps_a_malformed_success_body() {
    let receipt = admission_receipt(axum::http::StatusCode::ACCEPTED, b"not json");
    assert!(matches!(
        receipt,
        UserTurnReceipt::Accepted { turn_id: None }
    ));
}

#[tokio::test]
async fn passes_admission_rejections_through() {
    let state = std::sync::Arc::new(ServerState::default());
    let submission = HostTurnSubmission::new(std::sync::Arc::downgrade(&state));
    let receipt = submission
        .submit(UserTurnRequest {
            subject: UserTurnSubject::Device {
                owner_id: "local-user".to_owned(),
            },
            session_id: "session-1".to_owned(),
            idempotency_key: "key-2".to_owned(),
            input: "expanded prompt".to_owned(),
        })
        .await;

    let UserTurnReceipt::Rejected { status, body } = receipt else {
        panic!("expected a rejection");
    };
    assert_eq!(status, axum::http::StatusCode::NOT_FOUND.as_u16());
    assert_eq!(body["error"]["error_code"], "not_found");
}

#[test]
fn rejected_turn_keeps_request_and_queue_details() {
    let problem = admission_error(axum::http::StatusCode::TOO_MANY_REQUESTS,
        br#"{"code":"queue_full","detail":"session queue is full","retryable":true,"request_id":"req","details":{"queue_capacity":"4"}}"#);
    assert_eq!(problem["error"]["error_code"], "queue_full");
    assert_eq!(
        problem["error"]["details"],
        serde_json::json!({"request_id":"req","retryable":true,"queue_capacity":"4"})
    );
}
