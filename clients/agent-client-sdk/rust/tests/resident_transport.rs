use axum::{
    Json, Router,
    http::HeaderMap,
    routing::{get, post},
};
use codeagent_sdk::{ResidentOptions, resident_client_options};
use serde_json::json;
use std::{
    env, fs,
    path::Path,
    process::Command,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

#[tokio::test]
async fn data_clients_refresh_credentials_without_changing_the_host() {
    let tmp = tempfile::tempdir().unwrap();
    let helper = tmp
        .path()
        .join(format!("broker{}", env::consts::EXE_SUFFIX));
    let built = Command::new(env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/resident_broker.rs"))
        .args(["--edition", "2024", "-o"])
        .arg(&helper)
        .output()
        .unwrap();
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let observed = Arc::new(Mutex::new(Vec::new()));
    let captured = observed.clone();
    let app = Router::new()
        .route(
            "/api/v2/global/health",
            get(move |headers: HeaderMap| {
                let captured = captured.clone();
                async move {
                    captured
                        .lock()
                        .unwrap()
                        .push(headers["authorization"].to_str().unwrap().to_owned());
                    Json(json!({"healthy":true,"version":"fixture"}))
                }
            }),
        )
        .route(
            "/api/v2/auth/validate",
            post(|| async { Json(json!({"success":true,"message":"ok"})) }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let publish = |file: &str, token: &str, instance: &str| {
        let expiry = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 5;
        fs::write(
            tmp.path().join(file),
            json!({"protocol":1,"instance_id":instance.repeat(32),
            "address":address.to_string(),"token":token.repeat(32),"expiry":expiry})
            .to_string(),
        )
        .unwrap();
    };
    publish("initial.json", "11", "aa");
    publish("refresh.json", "22", "aa");
    let options = resident_client_options(ResidentOptions::new(helper, tmp.path().into()))
        .await
        .unwrap();
    assert!(
        options.auth_token.is_none(),
        "transport must own renewable authorization"
    );
    assert!(options.fetch.is_some());
    let client = codeagent_sdk::v2::create_code_agent_client_data(options)
        .await
        .unwrap();
    assert!(client.global_health().await.unwrap().healthy);
    publish("refresh.json", "33", "aa");
    assert!(client.global_health().await.unwrap().healthy);
    let before = observed.lock().unwrap().len();
    let headers = observed.lock().unwrap().clone();
    assert_eq!(
        headers.first().unwrap(),
        &format!("Bearer {}", "22".repeat(32))
    );
    assert_eq!(
        headers.last().unwrap(),
        &format!("Bearer {}", "33".repeat(32))
    );
    publish("refresh.json", "44", "bb");
    assert!(
        client.global_health().await.is_err(),
        "a new Core run requires explicit reconnection"
    );
    assert_eq!(observed.lock().unwrap().len(), before);
    drop(client);
    assert!(
        !server.is_finished(),
        "dropping a client must not stop its host"
    );
    server.abort();
}
