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

#[tokio::test]
async fn streamed_errors_and_disconnects_end_once_without_request_or_error_data() {
    use futures_util::stream;
    let (_guard, logs) = logs::capture();
    let app = middleware::apply(
        Router::new().route(
            "/fetch/{id}",
            get(|| async {
                Body::from_stream(stream::once(async {
                    Err::<axum::body::Bytes, _>(std::io::Error::other("private error"))
                }))
            }),
        ),
        None,
        |r, n| n.run(r),
        |_, _| {},
    );
    for read in [true, false] {
        let request = Request::get("/fetch/private-id?secret=private-query")
            .header(header::AUTHORIZATION, "Bearer private-token")
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        if read {
            assert!(to_bytes(response.into_body(), 256).await.is_err());
        }
    }
    let logs = logs();
    assert!(logs.contains("GET /fetch/{id}"));
    assert!(logs.contains("Server"));
    assert_eq!(logs.matches("response_body").count(), 1);
    assert_eq!(logs.matches("cancelled").count(), 1);
    assert!(!logs.contains("private"));
}

#[tokio::test]
async fn early_rejection_does_not_inherit_headers_or_log_a_custom_method() {
    let (_guard, logs) = logs::capture();
    let app = middleware::apply(
        Router::new().fallback(|| async { StatusCode::OK }),
        None,
        |_, _| async { axum::response::IntoResponse::into_response(StatusCode::UNAUTHORIZED) },
        |_, _| {},
    );
    let request = Request::builder()
        .method("PRIVATE-METHOD")
        .uri("/private-url")
        .header(
            "traceparent",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
        )
        .header("x-codeagent-journey-id", "1234567890abcdef1234567890abcdef")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.oneshot(request).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let logs = logs();
    assert!(logs.contains("rejected") && logs.contains("_OTHER"));
    for forbidden in [
        "PRIVATE-METHOD",
        "private-url",
        "4bf92f3577",
        "1234567890abcdef",
    ] {
        assert!(!logs.contains(forbidden));
    }
}
