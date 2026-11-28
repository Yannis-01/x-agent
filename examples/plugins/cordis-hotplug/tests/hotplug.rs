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
async fn actual_http_handlers_hot_swap_while_an_old_call_is_running_and_reclaim_after_disable() {
    let app = App::new(tokio::runtime::Handle::current(), "http://127.0.0.1:18888");
    assert_eq!(
        post(&app, "/api/invoke", json!({"text":"hello"})).await.0,
        503
    );
    assert_eq!(
        post(
            &app,
            "/api/enable",
            json!({"version":1,"expected_revision":0})
        )
        .await
        .0,
        200
    );
    let old_app = app.clone();
    let old = tokio::spawn(async move {
        post(
            &old_app,
            "/api/invoke",
            json!({"text":"Hello","delay_ms":100}),
        )
        .await
    });
    while app.snapshot()["calls"] != 1 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        post(
            &app,
            "/api/enable",
            json!({"version":2,"expected_revision":1})
        )
        .await
        .0,
        200
    );
    assert_eq!(app.snapshot()["resources"], 2);
    let new = post(&app, "/api/invoke", json!({"text":"Hello"})).await.1;
    assert_eq!(new["result"], "olleH");
    assert_eq!(new["version"], 2);
    let previous = old.await.unwrap().1;
    assert_eq!(previous["result"], "HELLO");
    assert_eq!(previous["version"], 1);
    assert_eq!(previous["pid"], new["pid"]);
    assert_eq!(
        post(&app, "/api/disable", json!({"expected_revision":2}))
            .await
            .0,
        200
    );
    assert_eq!(
        post(&app, "/api/invoke", json!({"text":"hello"})).await.0,
        503
    );
    app.close().await;
    assert_eq!(app.snapshot()["resources"], 0);
    assert_eq!(app.snapshot()["retired"], 2);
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
