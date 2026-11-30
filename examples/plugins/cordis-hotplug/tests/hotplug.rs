use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use cordis_hotplug::{App, router};
use serde_json::{Value, json};
use tower::ServiceExt;
async fn post(app: &App, path: &str, body: Value) -> (u16, Value) {
    let response = router(app.clone())
        .oneshot(
            Request::post(path)
                .header("Content-Type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status().as_u16();
    let body = to_bytes(response.into_body(), 65536).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap())
}
#[tokio::test]
async fn a_failed_upgrade_keeps_the_original_user_visible_tool() {
    let app = App::new(tokio::runtime::Handle::current(), "http://127.0.0.1:18888");
    post(
        &app,
        "/api/enable",
        json!({"version":1,"expected_revision":0}),
    )
    .await;
    assert_eq!(
        post(
            &app,
            "/api/enable",
            json!({"version":3,"expected_revision":1})
        )
        .await
        .0,
        422
    );
    let result = post(&app, "/api/invoke", json!({"text":"retained"})).await;
    assert_eq!(result.0, 200);
    assert_eq!(result.1["result"], "RETAINED");
    assert_eq!(app.snapshot()["revision"], 1);
    app.close().await;
}
