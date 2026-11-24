//! Turn 恢复只接收属于原命令的推进回执，重放沿用原幂等键。

use super::*;
use agent_contracts::ResumeTurn;
use axum::{
    extract::Path,
    http::{HeaderMap, StatusCode, header},
};
use serde_json::Value;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

#[tokio::test]
async fn resume_turn_rejects_invalid_receipts_and_keeps_exact_command_on_replay() {
    let valid = json!({"turn_id":"original","state":"Running","state_version":7});
    let replies = Arc::new(Mutex::new(VecDeque::from([
        (StatusCode::ACCEPTED, valid.clone()),
        (StatusCode::ACCEPTED, valid.clone()),
        (
            StatusCode::ACCEPTED,
            json!({"turn_id":"another","state":"Running","state_version":7}),
        ),
        (
            StatusCode::ACCEPTED,
            json!({"turn_id":"original","state":"Suspended","state_version":7}),
        ),
        (
            StatusCode::ACCEPTED,
            json!({"turn_id":"original","state":"Running","state_version":5}),
        ),
        (
            StatusCode::ACCEPTED,
            json!({"turn_id":"original","state":"Running","state_version":4}),
        ),
        (StatusCode::OK, valid),
    ])));
    let route = post(
        move |Path(id): Path<String>, headers: HeaderMap, Json(input): Json<Value>| {
            assert_eq!(id, "original");
            assert_eq!(headers[header::AUTHORIZATION], "Bearer exact-resume");
            assert_eq!(
                input,
                json!({"request_id":"request","idempotency_key":"retry","state_version":5})
            );
            let (status, receipt) = replies.lock().unwrap().pop_front().unwrap();
            async move { (status, Json(receipt)) }
        },
    );
    let (address, task) = listen(Router::new().route("/api/v1/turns/{id}/resume", route)).await;
    let client = Client::connect(address, Some("exact-resume"))
        .await
        .unwrap();
    let input = ResumeTurn {
        request_id: "request".into(),
        idempotency_key: "retry".into(),
        turn_id: "original".into(),
        state_version: 5,
    };
    let first = client.resume_turn(&input).await.unwrap();
    assert_eq!(first.state_version, 7);
    assert_eq!(client.resume_turn(&input).await.unwrap(), first);
    for _ in 0..4 {
        assert!(matches!(
            client.resume_turn(&input).await,
            Err(ClientError::Protocol(_))
        ));
    }
    assert!(matches!(
        client.resume_turn(&input).await,
        Err(ClientError::HttpStatus(200))
    ));
    task.abort();
}
