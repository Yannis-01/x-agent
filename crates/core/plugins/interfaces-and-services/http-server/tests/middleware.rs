use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
    routing::get,
};
use codeagent_plugin_http_server::middleware;
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

#[path = "support/logs.rs"]
mod logs;

#[tokio::test]
async fn panic_response_is_json_and_observed_once_with_its_final_status() {
    let (_guard, logs) = logs::capture();
    let statuses = Arc::new(Mutex::new(Vec::new()));
    let recorded = statuses.clone();
    let app = middleware::apply(
        Router::new().route("/", get(panicking_handler)),
        None,
        |request, next| next.run(request),
        move |status, _| recorded.lock().unwrap().push(status),
    );
    let response = app.oneshot(Request::new(Body::empty())).await.unwrap();
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "application/json; charset=utf-8"
    );
    let body = to_bytes(response.into_body(), 1024).await.unwrap();
    let body = std::str::from_utf8(&body).unwrap();
    assert!(body.contains("Unexpected server error"));
    assert!(!body.contains("private panic detail"));
    assert_eq!(
        *statuses.lock().unwrap(),
        [StatusCode::INTERNAL_SERVER_ERROR]
    );
    let output = logs();
    assert_eq!(output.matches("HTTP request panicked").count(), 1);
    assert!(!output.contains("http_request_failed"));
    assert!(!output.contains("private panic detail"));
}

async fn panicking_handler() -> StatusCode {
    panic!("private panic detail")
}
