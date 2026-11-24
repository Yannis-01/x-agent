//! 实际 CLI 的凭据边界、确认提示和不确定结果重放。

use super::*;
use std::{
    io::Write,
    net::SocketAddr,
    process::{Command, Output, Stdio},
};

#[tokio::test]
async fn decline_never_sends_confirmation_and_missing_launcher_never_connects() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let (address, task) = fixture(Arc::clone(&calls)).await;
    let missing = client(address, None, b"yes\n").await;
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("CODEAGENT_BEARER_TOKEN"));
    assert!(calls.lock().unwrap().is_empty());

    let declined = client(address, Some(TOKEN), b"no\n").await;
    assert!(!declined.status.success());
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].get("confirmation_token").is_none());
    assert!(!String::from_utf8_lossy(&declined.stderr).contains(CONFIRMATION));
    task.abort();
}

#[tokio::test]
async fn malformed_confirmation_receipt_replays_only_the_original_bound_payload() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let (address, task) = fixture(Arc::clone(&calls)).await;
    let confirmed = client(address, Some(TOKEN), b"yes\n").await;
    assert!(confirmed.status.success(), "{:?}", confirmed);
    assert_eq!(
        serde_json::from_slice::<Value>(&confirmed.stdout).unwrap(),
        json!({"phase":"ready","revision":8})
    );
    assert!(!String::from_utf8_lossy(&confirmed.stderr).contains(CONFIRMATION));
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[1], calls[2]);
    let mut confirmed = calls[0].clone();
    confirmed["confirmation_token"] = json!(CONFIRMATION);
    assert_eq!(calls[1], confirmed);
    task.abort();
}

async fn client(address: SocketAddr, token: Option<&'static str>, input: &'static [u8]) -> Output {
    tokio::task::spawn_blocking(move || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_codeagent-client"));
        command
            .args(["maintenance", "exit", "fixture-request", "fixture-key"])
            .env("CODEAGENT_ADDRESS", address.to_string())
            .env_remove("CODEAGENT_BEARER_TOKEN")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(token) = token {
            command.env("CODEAGENT_BEARER_TOKEN", token);
        }
        let mut child = command.spawn().unwrap();
        // 缺少令牌时 CLI 可在读取任何输入前返回。
        let stdin = child.stdin.take().unwrap().write_all(input);
        if token.is_some() {
            stdin.unwrap();
        }
        child.wait_with_output().unwrap()
    })
    .await
    .unwrap()
}

async fn fixture(calls: Arc<Mutex<Vec<Value>>>) -> (SocketAddr, JoinHandle<()>) {
    let router = Router::new()
        .route(
            PATH,
            get(|headers: HeaderMap| async move {
                assert_eq!(headers["authorization"], format!("Bearer {TOKEN}"));
                Json(json!({"phase":"maintenance","revision":7}))
            }),
        )
        .route(&format!("{PATH}/exit"), post(exit))
        .with_state(calls);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (address, task)
}

async fn exit(
    State(calls): State<Arc<Mutex<Vec<Value>>>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> axum::response::Response {
    assert_eq!(headers["authorization"], format!("Bearer {TOKEN}"));
    assert_eq!(body["expected_revision"], 7);
    let mut calls = calls.lock().unwrap();
    calls.push(body);
    match calls.len() {
        1 => (StatusCode::ACCEPTED, Json(preview())).into_response(),
        2 => (StatusCode::OK, "{").into_response(),
        _ => Json(json!({"phase":"ready","revision":8})).into_response(),
    }
}
