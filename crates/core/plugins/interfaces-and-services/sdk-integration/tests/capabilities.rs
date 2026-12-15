use axum::{
    Extension, Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use codeagent_plugin_sdk_integration::capabilities::{self, CapabilityInputs, PATH};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn get(app: Router, path: &str) -> (StatusCode, Value) {
    let response = app
        .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

#[tokio::test]
async fn discovery_describes_the_bound_surface() {
    let app = capabilities::routes().layer(Extension(CapabilityInputs {
        websocket: true,
        storage: true,
        browser_identity: true,
        ..Default::default()
    }));
    let (status, body) = get(app.clone(), PATH).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["protocol_version"], "codeagent.v1");
    assert_eq!(body["transports"], json!(["http", "websocket"]));
    let features = body["features"].as_array().unwrap();
    assert!(features.contains(&json!("browser_websocket_events")));
    assert!(features.contains(&json!("session_catalog")));
    assert!(!features.contains(&json!("diagnostics_export")));
    assert_eq!(
        get(app, "/api/v1/capabilities/missing").await.0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn disabled_transport_is_not_advertised() {
    let app = capabilities::routes().layer(Extension(CapabilityInputs {
        browser_identity: true,
        ..Default::default()
    }));
    let (status, body) = get(app, PATH).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["transports"], json!(["http"]));
    assert!(
        !body["features"]
            .as_array()
            .unwrap()
            .contains(&json!("browser_websocket_events"))
    );
}
