//! 原生维护协议通过真实回环 HTTP 验证。

use agent_client_sdk::{
    ClientError, MaintenanceAction, MaintenanceCommand, MaintenanceOperator, MaintenancePhase,
};
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post},
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::{net::TcpListener, task::JoinHandle};

#[path = "maintenance_operator/cli.rs"]
mod cli;

const PATH: &str = "/api/v1/admin/maintenance";
const TOKEN: &str = "fixture-native-launcher";
const CONFIRMATION: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[tokio::test]
async fn prepares_then_confirms_the_same_bound_command() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let (operator, server) = serve(
        Router::new()
            .route(PATH, get(status))
            .route(&format!("{PATH}/enter"), post(enter))
            .with_state(Arc::clone(&calls)),
    )
    .await;
    let initial = operator.status().await.unwrap();
    assert_eq!(initial.phase, MaintenancePhase::Ready);
    let preview = operator.prepare(&command(initial.revision)).await.unwrap();
    assert_eq!(preview.expires_in_seconds(), 60);
    assert!(!format!("{preview:?}").contains(CONFIRMATION));
    let (another, another_server) = serve(Router::new()).await;
    assert!(matches!(
        another.confirm(&preview).await,
        Err(ClientError::Protocol(_))
    ));
    let receipt = operator.confirm(&preview).await.unwrap();
    assert_eq!(receipt.phase, MaintenancePhase::Maintenance);
    assert_eq!(receipt.revision, 1);
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(
        calls[0],
        json!({"request_id":"测试 请求","idempotency_key":"fixture-key","expected_revision":0})
    );
    let mut duplicate = calls[0].clone();
    duplicate["confirmation_token"] = json!(CONFIRMATION);
    assert_eq!(calls[1], duplicate);
    another_server.abort();
    server.abort();
}

#[tokio::test]
async fn a_preview_with_the_wrong_http_status_is_never_used_as_confirmation() {
    let (operator, server) =
        serve(Router::new().route(&format!("{PATH}/enter"), post(|| async { Json(preview()) })))
            .await;
    assert!(matches!(
        operator.prepare(&command(0)).await,
        Err(ClientError::HttpStatus(200))
    ));
    server.abort();
}

#[tokio::test]
async fn maintenance_revisions_must_fit_the_schema_and_sqlite_range() {
    let limit = i64::MAX as u64;
    let (operator, server) = serve(
        Router::new()
            .route(
                PATH,
                get(move || async move { Json(json!({"phase":"ready","revision":limit + 1})) }),
            )
            .route(
                &format!("{PATH}/enter"),
                post(move |Json(body): Json<Value>| async move {
                    let expected = body["expected_revision"].as_u64().unwrap();
                    if body.get("confirmation_token").is_some() {
                        let revision = if expected == limit - 1 {
                            limit
                        } else {
                            limit + 1
                        };
                        (
                            StatusCode::OK,
                            Json(json!({"phase":"maintenance","revision":revision})),
                        )
                    } else {
                        (StatusCode::ACCEPTED, Json(preview()))
                    }
                }),
            ),
    )
    .await;
    assert!(matches!(
        operator.status().await,
        Err(ClientError::Protocol(_))
    ));
    assert!(matches!(
        operator.prepare(&command(limit + 1)).await,
        Err(ClientError::Protocol(_))
    ));
    let last = operator.prepare(&command(limit - 1)).await.unwrap();
    assert_eq!(operator.confirm(&last).await.unwrap().revision, limit);
    let invalid = operator.prepare(&command(limit)).await.unwrap();
    assert!(matches!(
        operator.confirm(&invalid).await,
        Err(ClientError::Protocol(_))
    ));
    server.abort();
}

fn command(expected_revision: u64) -> MaintenanceCommand {
    MaintenanceCommand {
        action: MaintenanceAction::Enter,
        expected_revision,
        request_id: "测试 请求".into(),
        idempotency_key: "fixture-key".into(),
    }
}

async fn serve(router: Router) -> (MaintenanceOperator, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let operator =
        MaintenanceOperator::from_launcher_token(listener.local_addr().unwrap(), TOKEN).unwrap();
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (operator, task)
}

async fn status(headers: HeaderMap) -> Json<Value> {
    assert_eq!(headers["authorization"], format!("Bearer {TOKEN}"));
    Json(json!({"phase":"ready","revision":0}))
}

async fn enter(
    State(calls): State<Arc<Mutex<Vec<Value>>>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    assert_eq!(headers["authorization"], format!("Bearer {TOKEN}"));
    let confirming = body.get("confirmation_token").is_some();
    calls.lock().unwrap().push(body);
    if confirming {
        (
            StatusCode::OK,
            Json(json!({"phase":"maintenance","revision":1})),
        )
    } else {
        (StatusCode::ACCEPTED, Json(preview()))
    }
}

fn preview() -> Value {
    json!({"state":"confirmation_required","confirmation_token":CONFIRMATION,"expires_in_seconds":60})
}
