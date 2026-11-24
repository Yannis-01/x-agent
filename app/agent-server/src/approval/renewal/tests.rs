//! 已经交给调度器的续期命令若失去响应，不能据此推断事务回滚。

use super::*;

#[tokio::test]
async fn disconnected_renewal_worker_reports_unknown_outcome_after_accepting_command() {
    let queue = ReapprovalQueue::default();
    let mut pending = queue.attach(&CheckpointSealKey::new([0; 32])).unwrap();
    let command = Renewal {
        previous_approval_id: "test".into(),
        input: RenewalInput {
            request_id: "request".into(),
            idempotency_key: "key".into(),
            turn_state_version: 1,
        },
    };
    let (result, ()) = tokio::join!(queue.submit(command), async {
        let received = pending.recv().await.unwrap();
        assert_eq!(received.command.as_record().request_id, "request");
        drop(received);
    });
    assert!(matches!(result, Err(ApprovalError::OutcomeUnknown)));
    let response = ApprovalError::OutcomeUnknown.into_response();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    let problem: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(problem["retryable"], false);
}
