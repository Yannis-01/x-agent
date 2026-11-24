//! 状态观测可以缺省，且只保留公开的无身份聚合读数。

use super::*;
use agent_client_sdk::ServiceStatus;
use serde_json::Value;

#[tokio::test]
async fn event_delivery_keeps_explicit_zero_and_drops_unrecognized_fields() {
    let mut wire = status();
    let known = event_delivery();
    wire["observations"]["event_delivery"] = known.clone();
    wire["observations"]["event_delivery"]["sse"]["session_id"] = json!("unknown-extension");
    let serialized = serde_json::to_value(query(wire).await.unwrap()).unwrap();
    assert_eq!(serialized["observations"]["event_delivery"], known);

    let legacy = serde_json::to_value(query(status()).await.unwrap()).unwrap();
    assert!(legacy["observations"].get("event_delivery").is_none());
}

#[tokio::test]
async fn event_delivery_rejects_incomplete_or_inconsistent_samples() {
    for (field, value) in [
        ("sampled_connections", 4),
        ("sampled_connections", 0),
        ("sampled_connections", 1),
        ("max_pending_durable_events", 10),
    ] {
        let mut invalid = event_delivery();
        invalid["sse"][field] = json!(value);
        assert_invalid_delivery(invalid).await;
    }
    let mut missing_transport = event_delivery();
    missing_transport.as_object_mut().unwrap().remove("sse");
    assert_invalid_delivery(missing_transport).await;
    assert_invalid_delivery(Value::Null).await;
}

async fn assert_invalid_delivery(value: Value) {
    let mut wire = status();
    wire["observations"]["event_delivery"] = value;
    assert!(matches!(query(wire).await, Err(ClientError::Decode(_))));
}

async fn query(wire: Value) -> Result<ServiceStatus, ClientError> {
    let (address, task) =
        listen(Router::new().route("/api/v1/status", get(move || async move { Json(wire) }))).await;
    let client = Client::connect(address, None).await.unwrap();
    let result = client.service_status().await;
    task.abort();
    result
}

fn status() -> Value {
    json!({
        "status": "ready", "active_sessions": 0,
        "observations": { "cordis": { "active_fibers": 3, "pending_fibers": 0,
            "transitioning_fibers": 0, "unavailable_fibers": 0 } },
    })
}

fn event_delivery() -> Value {
    json!({
        "sse": { "active_connections": 3, "sampled_connections": 2,
            "pending_durable_events": 9, "max_pending_durable_events": 7 },
        "native_websocket": { "active_connections": 0, "sampled_connections": 0,
            "pending_durable_events": 0, "max_pending_durable_events": 0 },
        "browser_websocket": { "active_connections": 1, "sampled_connections": 1,
            "pending_durable_events": 2, "max_pending_durable_events": 2 },
    })
}
