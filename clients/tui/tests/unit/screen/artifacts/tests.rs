//! 终端按当前已授权会话列出产物摘要，分页状态随连接释放。

use super::*;
use axum::{Json, Router, extract::Request, middleware, routing::get};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;

#[tokio::test]
async fn shows_names_and_digests_and_releases_the_page_boundary_when_reconnecting() {
    let paths = Arc::new(Mutex::new(Vec::new()));
    let requests = paths.clone();
    let routes = Router::new()
        .route("/api/v1/capabilities", get(|| async { Json(json!({
            "protocol_version":"codeagent.v1","transports":["sse"],"features":["session_artifacts"]
        })) }))
        .route("/api/v1/sessions/current/artifacts", get(|axum::extract::RawQuery(query): axum::extract::RawQuery| async move {
            let end = format!("{:064x}", 50);
            let digest = "a".repeat(64);
            if query.is_some() {
                assert_eq!(query.as_deref(), Some(format!("after={end}").as_str()));
                return Json(json!({"artifacts":[{"artifact_id":format!("{:064x}", 51),"content_digest":digest}],"next_after":null}));
            }
            let artifacts: Vec<Value> = (1..=50).map(|id| json!({"artifact_id":format!("{id:064x}"),"content_digest":digest})).collect();
            Json(json!({"artifacts":artifacts,"next_after":end}))
        }))
        .layer(middleware::from_fn(move |request: Request, next: middleware::Next| {
            let requests = requests.clone();
            async move {
                if request.uri().path() != "/api/v1/capabilities" {
                    assert_eq!(request.headers()["authorization"], "Bearer fixture");
                    requests.lock().unwrap().push((request.method().clone(), request.uri().path().to_owned()));
                }
                next.run(request).await
            }
        }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let client = Client::connect(address, Some("fixture")).await.unwrap();
    let mut screen = Screen::new("current".into(), Vec::new());
    assert!(screen.show_artifacts(&client, true).await.is_err());
    screen.show_artifacts(&client, false).await.unwrap();
    screen.show_artifacts(&client, true).await.unwrap();
    screen.show_artifacts(&client, false).await.unwrap();
    screen.clear_connection_pins();
    assert!(screen.show_artifacts(&client, true).await.is_err());
    let output = String::from_utf8(screen.output).unwrap();
    assert!(output.contains(&format!("{:064x}.txt · SHA-256 {}", 51, "a".repeat(64))));
    let paths = paths.lock().unwrap();
    assert_eq!(paths.len(), 3);
    assert!(
        paths
            .iter()
            .all(|(method, route)| *method == axum::http::Method::GET
                && route == "/api/v1/sessions/current/artifacts")
    );
    server.abort();
}
