//! 手动模型探测读取当前凭据，无需 Session 或 Turn 凭据绑定。

use super::*;

#[tokio::test]
async fn manual_model_health_uses_the_current_credential_after_rotation() {
    let directory = tempfile::tempdir().unwrap();
    let vault = Arc::new(MemoryVault::default());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider =
        LoopbackModelProvider::new(listener.local_addr().unwrap(), "fixture", None).unwrap();
    let (seen, mut events) = mpsc::unbounded_channel();
    let model = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new()
                .route("/v1/chat/completions", post(complete))
                .with_state(Model {
                    seen,
                    release: Arc::new(Notify::new()),
                }),
        )
        .await
        .unwrap();
    });
    let (address, stop, running, _) = start(directory.path(), provider, vault.clone()).await;

    let (old_version, _) = rotate(address, "check-old", None, OLD).await;
    assert_seen(&mut events, "OK", OLD).await;
    check(address, "healthy").await;
    assert_seen(&mut events, "OK", OLD).await;

    let (new_version, _) = rotate(address, "check-new", Some(&old_version), NEW).await;
    assert_seen(&mut events, "OK", NEW).await;
    check(address, "healthy").await;
    assert_seen(&mut events, "OK", NEW).await;

    vault.remove(&new_version).unwrap();
    check(address, "unavailable").await;
    assert!(matches!(
        events.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));

    stop.send(()).unwrap();
    running.await.unwrap().unwrap();
    model.abort();
}

async fn check(address: SocketAddr, expected: &str) {
    let (status, body) = request(
        address,
        "POST",
        "/api/v1/status/health-check",
        "",
        &json!({}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["external_dependencies"], "not_checked");
    assert_eq!(body["model_dependency"], expected);
    let encoded = body.to_string();
    assert!(!encoded.contains(OLD) && !encoded.contains(NEW));
}
