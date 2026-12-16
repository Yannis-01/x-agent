use crate::web_client::{PAGE, SCRIPT, WebOrigin, page, script, start};
use axum::{
    Extension, Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
    response::Response,
    routing::{get, post},
};
use serde_json::Value;
use tower::ServiceExt;

fn app(origin: &str) -> Router {
    Router::new()
        .route(PAGE, get(page))
        .route(SCRIPT, get(script))
        .route("/api/v2/web/start", post(start))
        .layer(Extension(WebOrigin(origin.to_string())))
        .with_state(())
}

async fn send(app: Router, request: Request<Body>) -> Response {
    app.oneshot(request).await.unwrap()
}

async fn text(response: Response) -> String {
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn start_request(body: &'static str) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri("/api/v2/web/start")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .unwrap()
}

#[tokio::test]
async fn page_serves_html() {
    let request = Request::builder().uri(PAGE).body(Body::empty()).unwrap();
    let response = send(app("http://127.0.0.1:43123"), request).await;
    assert_eq!(response.status(), StatusCode::OK);
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(content_type.contains("text/html"));
    assert!(text(response).await.contains("<html"));
}

#[tokio::test]
async fn script_serves_javascript() {
    let request = Request::builder()
        .uri(SCRIPT)
        .body(Body::empty())
        .unwrap();
    let response = send(app("http://127.0.0.1:43123"), request).await;
    assert_eq!(response.status(), StatusCode::OK);
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(content_type.contains("text/javascript"));
    assert!(text(response).await.contains("fetch"));
}

#[tokio::test]
async fn start_returns_loopback_origin() {
    let response = send(
        app("http://127.0.0.1:43123"),
        start_request("{}"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let json: Value = serde_json::from_str(&text(response).await).unwrap();
    assert_eq!(json["host"], "127.0.0.1");
    assert_eq!(json["port"].as_u64(), Some(43123));
    assert!(json["displayUrl"].as_str().unwrap().ends_with("/web"));
    assert_eq!(json["ready"], true);
}

#[tokio::test]
async fn start_rejects_client_supplied_origin_fields() {
    for body in [
        r#"{"host":"127.0.0.1"}"#,
        r#"{"displayUrl":"http://127.0.0.1:43123/web"}"#,
    ] {
        let response = send(app("http://127.0.0.1:43123"), start_request(body)).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
}

#[tokio::test]
async fn start_rejects_non_loopback_origin() {
    let response = send(
        app("http://192.168.10.20:43123"),
        start_request("{}"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
}
