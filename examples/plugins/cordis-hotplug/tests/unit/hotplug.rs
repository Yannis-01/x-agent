use crate::{App, router};
use axum::{
    body::{Body, to_bytes},
    http::Request,
};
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
    let gate = std::sync::Arc::new(tokio::sync::Notify::new());
    *app.metrics.call_gate.lock().unwrap() = Some(gate.clone());
    let old_app = app.clone();
    let old = tokio::spawn(async move {
        post(
            &old_app,
            "/api/invoke",
            json!({"text":"Hello","delay_ms":0}),
        )
        .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while app.snapshot()["calls"] != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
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
    gate.notify_one();
    let previous = tokio::time::timeout(std::time::Duration::from_secs(3), old)
        .await
        .unwrap()
        .unwrap()
        .1;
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn snapshots_do_not_pair_a_new_version_with_a_previous_route_revision() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };
    let app = App::new(tokio::runtime::Handle::current(), "http://127.0.0.1:18888");
    let done = Arc::new(AtomicBool::new(false));
    let samples = Arc::new(AtomicUsize::new(0));
    let stopping = done.clone();
    let count = samples.clone();
    let reader = app.clone();
    let reading = std::thread::spawn(move || {
        while !stopping.load(Ordering::SeqCst) {
            let state = reader.snapshot();
            let revision = state["revision"].as_u64().unwrap();
            if revision > 0 {
                assert_eq!(state["version"], if revision % 2 == 1 { 1 } else { 2 });
            }
            count.fetch_add(1, Ordering::SeqCst);
        }
    });
    for revision in 0..100 {
        let response = post(
            &app,
            "/api/enable",
            json!({"version":if revision % 2 == 0 { 1 } else { 2 }, "expected_revision":revision}),
        )
        .await;
        assert_eq!(response.0, 200);
    }
    done.store(true, Ordering::SeqCst);
    reading.join().unwrap();
    assert!(samples.load(Ordering::SeqCst) > 0);
    app.close().await;
}
