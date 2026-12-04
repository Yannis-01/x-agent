//! 独立验证协议兼容性与流式传输边界。

use axum::{
    Json, Router,
    body::Body,
    http::Response,
    routing::{get, post},
};
use bytes::Bytes;
use core_contracts::{ApprovalDecision, ApprovalDecisionKind, SessionId, ValidationError};
use core_sdk::{
    ApprovalBinding, Client, ClientError, SessionLifecycleCommand, SubscriptionTransport,
};
use futures_util::stream;
use serde_json::json;
use std::{convert::Infallible, net::SocketAddr};
use tokio::{net::TcpListener, task::JoinHandle};

const SESSION: &str = "s-test";

#[path = "transport_contract/backup_status.rs"]
mod backup_status;
#[path = "transport_contract/branches.rs"]
mod branches;
#[path = "transport_contract/browser_bootstrap.rs"]
mod browser_bootstrap;
#[path = "transport_contract/credentials.rs"]
mod credentials;
#[path = "transport_contract/diagnostics.rs"]
mod diagnostics;
#[path = "transport_contract/manual_backup.rs"]
mod manual_backup;
#[path = "transport_contract/manual_health.rs"]
mod manual_health;
#[path = "transport_contract/manual_health_cli.rs"]
mod manual_health_cli;
#[path = "transport_contract/model_selection.rs"]
mod model_selection;
#[path = "transport_contract/notifications.rs"]
mod notifications;
#[path = "transport_contract/plugin_emergency.rs"]
mod plugin_emergency;
#[path = "transport_contract/plugin_lifecycle.rs"]
mod plugin_lifecycle;
#[path = "transport_contract/plugin_lifecycle_cli.rs"]
mod plugin_lifecycle_cli;
#[path = "transport_contract/plugins.rs"]
mod plugins;
#[path = "transport_contract/profile_operator.rs"]
mod profile_operator;
#[path = "transport_contract/recovery_report.rs"]
mod recovery_report;
#[path = "transport_contract/runtime_approval.rs"]
mod runtime_approval;
#[path = "transport_contract/service_status.rs"]
mod service_status;
#[path = "transport_contract/session_artifacts.rs"]
mod session_artifacts;
#[path = "transport_contract/session_deletion.rs"]
mod session_deletion;
#[path = "transport_contract/session_export.rs"]
mod session_export;
#[path = "transport_contract/session_resume.rs"]
mod session_resume;
#[path = "transport_contract/turn_resume.rs"]
mod turn_resume;
#[path = "transport_contract/websocket_controls.rs"]
mod websocket_controls;

#[tokio::test]
async fn rejects_lifecycle_receipts_for_another_session_state_or_version() {
    use axum::extract::Path;

    let route = post(|Path(id): Path<String>| async move {
        let (session, state, version) = match id.as_str() {
            "wrong-session" => ("other-session", "Archived", 2),
            "wrong-state" => ("wrong-state", "Active", 2),
            _ => ("wrong-version", "Archived", 3),
        };
        Json(json!({"session_id":session,"state":state,"state_version":version}))
    });
    let (address, task) = listen(Router::new().route("/api/v1/sessions/{id}/archive", route)).await;
    let client = Client::connect(address, None).await.unwrap();
    let command = SessionLifecycleCommand {
        request_id: "archive-request".into(),
        idempotency_key: "archive-key".into(),
        state_version: 1,
    };
    for id in ["wrong-session", "wrong-state", "wrong-version"] {
        assert!(matches!(
            client.archive_session(&SessionId::from(id), &command).await,
            Err(ClientError::Protocol(_))
        ));
    }
    let mut invalid = command;
    invalid.state_version = -1;
    assert!(matches!(
        client
            .archive_session(&SessionId::from(SESSION), &invalid)
            .await,
        Err(ClientError::InvalidCommand(
            ValidationError::InvalidStateVersion
        ))
    ));
    task.abort();
}

#[tokio::test]
async fn backup_rejects_foreign_or_malformed_cursors_and_handles_missing_service_metadata() {
    use axum::extract::Path;

    let route = get(|Path(id): Path<String>| async move {
        let body = match id.as_str() {
            "foreign" => json!({"last_successful_full_backup_unix_seconds": 1,
                "recoverable_cursor": null, "current_cursor": "other-session:3"}),
            "malformed" => json!({"last_successful_full_backup_unix_seconds": 1,
                "recoverable_cursor": "malformed:-1", "current_cursor": null}),
            _ => json!({"last_successful_full_backup_unix_seconds": null,
                "recoverable_cursor": "unverified:0", "current_cursor": null}),
        };
        Json(body)
    });
    let routes = Router::new()
        .route("/api/v1/sessions/{id}/backup", route)
        .route(
            "/api/v1/status",
            get(|| async { Json(json!({"status":"ready","active_sessions":0})) }),
        );
    let (address, task) = listen(routes).await;
    let client = Client::connect(address, None).await.unwrap();
    for id in ["foreign", "malformed", "unverified"] {
        assert!(matches!(
            client.session_backup_status(&SessionId::from(id)).await,
            Err(ClientError::Protocol(_))
        ));
    }
    let status = client.service_status().await.unwrap();
    assert_eq!(status.last_successful_full_backup_unix_seconds, None);
    assert_eq!(status.backup_retention_days, None);
    assert_eq!(status.last_backup_recovery, None);
    assert_eq!(status.storage_fault, None);
    assert!(!status.can_stop);
    assert_eq!(status.can_logout, None);
    assert!(!status.can_create_backup);
    task.abort();
}

#[tokio::test]
async fn service_status_preserves_credential_scoped_controls_in_cli_json() {
    let routes = Router::new().route(
        "/api/v1/status",
        get(|| async {
            Json(json!({
                "status": "ready",
                "active_sessions": 1,
                "can_stop": false,
                "can_logout": true,
                "can_create_backup": true,
            }))
        }),
    );
    let (address, task) = listen(routes).await;
    let client = Client::connect(address, None).await.unwrap();
    let status = client.service_status().await.unwrap();
    assert!(!status.can_stop);
    assert_eq!(status.can_logout, Some(true));
    assert!(status.can_create_backup);
    let serialized = serde_json::to_value(status).unwrap();
    assert_eq!(serialized["can_stop"], false);
    assert_eq!(serialized["can_logout"], true);
    assert_eq!(serialized["can_create_backup"], true);
    task.abort();
}

#[tokio::test]
async fn service_status_preserves_the_structured_storage_maintenance_reason() {
    let routes = Router::new().route(
        "/api/v1/status",
        get(|| async {
            Json(json!({
                "status": "maintenance",
                "active_sessions": 0,
                "storage_fault": "critical_schema_missing",
                "can_stop": true,
                "can_create_backup": false,
            }))
        }),
    );
    let (address, task) = listen(routes).await;
    let client = Client::connect(address, None).await.unwrap();
    let status = client.service_status().await.unwrap();
    assert_eq!(
        status.storage_fault,
        Some(core_sdk::RuntimeStorageFault::CriticalSchemaMissing)
    );
    assert!(status.can_stop);
    assert!(!status.can_create_backup);
    assert_eq!(
        serde_json::to_value(status).unwrap()["storage_fault"],
        "critical_schema_missing"
    );
    task.abort();
}

#[tokio::test]
async fn rejects_a_message_response_for_another_session_or_reference() {
    let route = get(
        |axum::extract::Path((_, id)): axum::extract::Path<(String, String)>| async move {
            let (session, message) = if id == "wrong-session" {
                ("private-session", id.as_str())
            } else {
                (SESSION, "other-message")
            };
            Json(
                json!({ "session_id": session, "turn_id": "turn", "message_id": message, "text": "body" }),
            )
        },
    );
    let (address, task) =
        listen(Router::new().route("/api/v1/sessions/{id}/messages/{message}", route)).await;
    let client = Client::connect(address, None).await.unwrap();
    for id in ["wrong-session", "wrong-message"] {
        assert!(matches!(
            client.get_message(&SessionId::from(SESSION), id).await,
            Err(ClientError::Protocol(_))
        ));
    }
    task.abort();
}

async fn listen(app: Router) -> (SocketAddr, JoinHandle<()>) {
    let app = app.route("/api/v1/capabilities", get(|| async {
        Json(json!({"protocol_version":"codeagent.v1","transports":["http","sse"],"features":[]}))
    }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (address, task)
}

#[tokio::test]
async fn sse_can_read_fragmented_frames_and_does_not_advance_on_a_gap() {
    const EPOCH: &str = "0123456789abcdef0123456789abcdef";
    let route = get(|| async move {
        let mut body = format!(
            ": cadence\r\n\r\nevent: server.connected\r\ndata: {{\"epoch\":\"{EPOCH}\"}}\r\n\r\n",
        );
        for (bus, business) in [(1, 1), (2, 3)] {
            let id = format!("evt_{EPOCH}_{bus}");
            let envelope = json!({
                "type": "session.updated", "id": id, "sourceSequence": bus,
                "properties": {
                    "sessionID": SESSION, "sessionSequence": business, "eventVersion": 1,
                    "eventType": "demo", "eventID": format!("e{business}"),
                    "occurredAt": "2026-11-22T00:00:00Z", "payload": null,
                }
            });
            body.push_str(&format!("event: session.updated\r\nid: {id}\r\n"));
            for line in serde_json::to_string_pretty(&envelope).unwrap().lines() {
                body.push_str(&format!("data: {line}\r\n"));
            }
            body.push_str("\r\n");
        }
        let bytes: Vec<_> = body
            .as_bytes()
            .chunks(7)
            .map(|part| Ok::<_, Infallible>(Bytes::copy_from_slice(part)))
            .collect();
        Response::builder()
            .header("content-type", "text/event-stream; charset=utf-8")
            .body(Body::from_stream(stream::iter(bytes)))
            .unwrap()
    });
    let (address, task) = listen(Router::new().route("/api/v1/event", route).route(
        "/api/v1/event/snapshot",
        get(|| async {
            Json(json!({
                "epoch": EPOCH, "last_event_id": format!("evt_{EPOCH}_0"), "source_sequence": 0,
                "state": {"sessions": [{"snapshot": {"session_id": SESSION,
                    "state": "Active", "state_version": 0, "last_sequence": 0}}]}
            }))
        }),
    ))
    .await;
    let client = Client::connect(address, None).await.unwrap();
    let mut subscription = client
        .subscribe_events(&SessionId::from(SESSION), SubscriptionTransport::Sse, None)
        .await
        .unwrap()
        .subscription;
    let first = subscription.next_event().await.unwrap().unwrap();
    assert_eq!(first.payload, Some(serde_json::Value::Null));
    assert_eq!(subscription.cursor().sequence(), 1);
    assert!(matches!(
        subscription.next_event().await,
        Err(ClientError::Protocol(_))
    ));
    assert_eq!(subscription.cursor().sequence(), 1);
    task.abort();
}

#[tokio::test]
async fn rejects_batch_cursor_that_would_skip_committed_events() {
    let route = get(|| async {
        Json(json!({
            "session_id":"s-test",
            "events":[{
                "event_id":"e1","event_type":"demo","event_version":1,"durability":"durable",
                "session_id":"s-test","sequence":1,"cursor":"s-test:1",
                "occurred_at":"2026-11-22T00:00:00Z","payload":{}
            }],
            "next_cursor":"s-test:3",
            "has_more":true
        }))
    });
    let (address, task) = listen(Router::new().route("/api/v1/sessions/{id}/events", route)).await;
    let client = Client::connect(address, None).await.unwrap();
    assert!(matches!(
        client
            .read_events(&SessionId::from(SESSION), None, 10)
            .await,
        Err(ClientError::Protocol(_))
    ));
    task.abort();
}

#[tokio::test]
async fn approval_response_preserves_the_request_binding_and_control_version() {
    let route = post(|Json(body): Json<serde_json::Value>| async move {
        assert_eq!(body["request_id"], "approval-request");
        assert_eq!(body["idempotency_key"], "approval-key");
        assert_eq!(body["turn_state_version"], 4);
        assert_eq!(body["decision"], "denied");
        assert_eq!(body["turn_id"], "t1");
        assert_eq!(body["plugin_id"], "plugin");
        assert_eq!(body["parameter_digest"], "sha256:example");
        assert!(body.get("now").is_none());
        Json(json!({"approval_id":"a1","state":"resolved"}))
    });
    let (address, task) = listen(Router::new().route("/api/v1/approvals/a1/respond", route)).await;
    let client = Client::connect(address, None).await.unwrap();
    let command = ApprovalDecision {
        request_id: "approval-request".into(),
        idempotency_key: "approval-key".into(),
        approval_id: "a1".into(),
        decision: ApprovalDecisionKind::Denied,
        turn_state_version: 4,
    };
    let binding = ApprovalBinding {
        subject_id: "subject".into(),
        session_id: "session".into(),
        turn_id: "t1".into(),
        plugin_id: "plugin".into(),
        plugin_version: "1.0.0".into(),
        capability: "tool".into(),
        action: "preview".into(),
        parameter_digest: "sha256:example".into(),
        permissions: vec!["read".into()],
        risk: "high".into(),
        policy_version: "policy-v1".into(),
    };
    let receipt = client.approve_action(&command, &binding).await.unwrap();
    assert_eq!(receipt.approval_id, "a1");
    task.abort();
}

#[test]
fn decodes_host_error_envelope_and_legacy_problem_details() {
    let nested: core_sdk::ProblemDetails = serde_json::from_value(json!({
        "error": {
            "code": "not_found",
            "error_code": "server.route_not_found",
            "message": "Route not found"
        }
    }))
    .unwrap();
    assert_eq!(nested.code, "not_found");
    assert_eq!(nested.error_code.as_deref(), Some("server.route_not_found"));
    assert_eq!(nested.detail, "Route not found");

    let legacy: core_sdk::ProblemDetails = serde_json::from_value(json!({
        "status": 404,
        "code": "not_found",
        "detail": "Session not found",
        "retryable": false
    }))
    .unwrap();
    assert_eq!(legacy.status, 404);
    assert_eq!(legacy.detail, "Session not found");
    assert_eq!(legacy.error_code, None);
    assert_eq!(legacy.reported_retryable(), Some(false));
}
