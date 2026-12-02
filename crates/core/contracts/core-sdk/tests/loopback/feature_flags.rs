use super::{ServerState, SqliteStore, TcpListener};
use axum::{
    Router,
    extract::Request,
    http::{HeaderMap, StatusCode},
    middleware,
    routing::get,
};
use std::{future::pending, sync::Arc, time::Duration};
use tokio::{process::Command, sync::Notify, time::timeout};

#[tokio::test]
async fn headless_command_finishes_while_flaghub_refresh_is_pending() {
    let home = tempfile::tempdir().unwrap();
    let refresh_started = Arc::new(Notify::new());
    let started = refresh_started.clone();
    let flags_router = Router::new().route(
        "/ff/config/version",
        get(move |headers: HeaderMap| async move {
            assert_eq!(headers["authorization"], "Bearer headless-project");
            assert!(!headers.contains_key("x-auth-token"));
            started.notify_one();
            pending::<StatusCode>().await
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let flags_address = listener.local_addr().unwrap();
    let flags = tokio::spawn(async move { axum::serve(listener, flags_router).await.unwrap() });

    let mut state = ServerState::with_storage(SqliteStore::open_in_memory().unwrap());
    state.auth_token = Some("test-device-token".into());
    let router = core_bootstrap::router(state).layer(middleware::from_fn(
        move |request: Request, next: middleware::Next| {
            let started = refresh_started.clone();
            async move {
                if request.uri().path() == "/api/v1/status" {
                    // The command is active while its independent FlagHub request is in flight.
                    timeout(Duration::from_secs(5), started.notified())
                        .await
                        .expect("headless startup must start the FlagHub refresh");
                }
                next.run(request).await
            }
        },
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let core = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let output = timeout(
        Duration::from_secs(8),
        Command::new(env!("CARGO_BIN_EXE_codeagent-client"))
            .args(["server", "status"])
            .env("CODEAGENT_ADDRESS", address.to_string())
            .env("CODEAGENT_BEARER_TOKEN", "test-device-token")
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .env("FF_API_BASE_URL", format!("http://{flags_address}"))
            .env("FF_SDK_KEY", "headless-project")
            .env_remove("CODEAGENT3_X_AUTH_TOKEN")
            .kill_on_drop(true)
            .output(),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let status: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(status["status"].is_string());
    assert!(!home.path().join(".cac/feature-flag-cache.json").exists());
    flags.abort();
    core.abort();
}
