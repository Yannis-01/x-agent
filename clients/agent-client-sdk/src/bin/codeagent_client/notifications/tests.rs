use super::*;
use axum::{
    Json, Router,
    extract::Request,
    http::StatusCode,
    middleware,
    response::IntoResponse,
    routing::{get, post},
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;

const ACK_PATH: &str = "/api/v1/notifications/notice-test/acknowledge";

#[tokio::test]
async fn managed_acknowledgement_uses_maintenance_credential_before_any_write() {
    let (address, client, calls, server) = fixture("maintenance", false).await;
    confirmation()
        .execute(&client, true, || {
            Ok(Some(MaintenanceClient::connect(address, "maintenance")?))
        })
        .await
        .unwrap();
    assert_eq!(
        calls.lock().unwrap().as_slice(),
        [
            ("/api/v1/capabilities".into(), "Bearer ordinary".into()),
            ("/api/v1/status".into(), "Bearer ordinary".into()),
            (ACK_PATH.into(), "Bearer maintenance".into()),
        ]
    );
    server.abort();
}

#[tokio::test]
async fn missing_maintenance_credential_never_sends_ordinary_acknowledgement() {
    let (_, client, calls, server) = fixture("maintenance", false).await;
    assert!(
        confirmation()
            .execute(&client, true, || Ok(None))
            .await
            .is_err()
    );
    assert_eq!(
        calls.lock().unwrap().as_slice(),
        [
            ("/api/v1/capabilities".into(), "Bearer ordinary".into()),
            ("/api/v1/status".into(), "Bearer ordinary".into()),
        ]
    );
    server.abort();
}

#[tokio::test]
async fn ordinary_health_and_an_explicit_bearer_never_open_the_maintenance_slot() {
    for (status, managed) in [("ready", true), ("maintenance", false)] {
        let (_, client, calls, server) = fixture(status, false).await;
        confirmation()
            .execute(&client, managed, || {
                panic!("unneeded maintenance credentials")
            })
            .await
            .unwrap();
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), if managed { 3 } else { 2 });
        assert_eq!(
            calls.last().unwrap(),
            &(ACK_PATH.into(), "Bearer ordinary".into())
        );
        server.abort();
    }
}

#[tokio::test]
async fn ordinary_authentication_lost_during_status_checks_maintenance_state_before_writing() {
    for state in ["maintenance", "ready"] {
        let (address, client, calls, server) = fixture(state, true).await;
        let result = confirmation()
            .execute(&client, true, || {
                Ok(Some(MaintenanceClient::connect(address, "maintenance")?))
            })
            .await;
        let calls = calls.lock().unwrap();
        assert_eq!(
            calls[1],
            ("/api/v1/status".into(), "Bearer ordinary".into())
        );
        assert_eq!(
            calls[2],
            ("/api/v1/status".into(), "Bearer maintenance".into())
        );
        if state == "maintenance" {
            result.unwrap();
            assert_eq!(calls[3], (ACK_PATH.into(), "Bearer maintenance".into()));
        } else {
            assert!(result.is_err());
            assert_eq!(calls.len(), 3);
        }
        server.abort();
    }
}

#[tokio::test]
async fn ordinary_inbox_read_does_not_probe_status_or_use_a_scoped_credential() {
    let (_, client, calls, server) = fixture("maintenance", false).await;
    Command::parse(&["list"])
        .unwrap()
        .execute(&client, true, || {
            panic!("reading an authenticated inbox needs no alternate credential")
        })
        .await
        .unwrap();
    assert_eq!(
        calls.lock().unwrap().as_slice(),
        [
            ("/api/v1/capabilities".into(), "Bearer ordinary".into()),
            ("/api/v1/notifications".into(), "Bearer ordinary".into()),
        ]
    );
    server.abort();
}

type Calls = Arc<Mutex<Vec<(String, String)>>>;

async fn fixture(
    status: &'static str,
    reject_ordinary_status: bool,
) -> (
    std::net::SocketAddr,
    Client,
    Calls,
    tokio::task::JoinHandle<()>,
) {
    let calls = Calls::default();
    let captured = calls.clone();
    let routes = Router::new()
        .route("/api/v1/capabilities", get(|| async { Json(json!({
            "protocol_version":"codeagent.v1", "transports":["http"], "features":["notification_inbox"]
        })) }))
        .route("/api/v1/status", get(move |headers: axum::http::HeaderMap| async move {
            if reject_ordinary_status && headers["authorization"] == "Bearer ordinary" {
                return StatusCode::UNAUTHORIZED.into_response();
            }
            Json(json!({"status": status, "active_sessions": 0})).into_response()
        }))
        .route(ACK_PATH, post(|Json(input): Json<Value>| async move {
            assert_eq!(input, json!({"event_id": "event-test", "request_id": "request",
                "idempotency_key": "key", "resource_version": 1}));
            Json(json!({"notification_id": "notice-test", "event_id": "event-test",
                "resource_version": 1, "state": "acknowledged", "acknowledged_at": "2026-11-23T00:00:00Z"}))
        }))
        .route("/api/v1/notifications", get(|| async {
            Json(json!({"notifications": [], "next_after": null}))
        }))
        .layer(middleware::from_fn(move |request: Request, next: middleware::Next| {
            let captured = captured.clone();
            async move {
                captured.lock().unwrap().push((request.uri().path().into(),
                    request.headers()["authorization"].to_str().unwrap().into()));
                next.run(request).await
            }
        }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let client = Client::connect(address, Some("ordinary")).await.unwrap();
    (address, client, calls, server)
}

fn confirmation() -> Command {
    Command::parse(&[
        "acknowledge",
        "notice-test",
        "event-test",
        "request",
        "key",
        "1",
    ])
    .unwrap()
}
