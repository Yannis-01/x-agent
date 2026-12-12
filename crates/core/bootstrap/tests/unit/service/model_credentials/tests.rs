//! 使用实际 HTTP 调度器与模型传输验证轮换，凭据后端由测试内存替代。

use super::*;
use crate::service::builtin_runtime::BuiltinRuntime;
use crate::{ArtifactGateway, LocalService};
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
    routing::post,
};
use codeagent_plugin_model_providers::{LoopbackModelPlugin, LoopbackModelService};
use serde_json::{Value, json};
use std::{net::SocketAddr, path::Path};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{Notify, mpsc, oneshot},
    time::timeout,
};

#[path = "tests/maintenance_cleanup.rs"]
mod maintenance_cleanup;
#[path = "tests/manual_health.rs"]
mod manual_health;
#[path = "tests/probe.rs"]
mod probe;

const AUTH: &str = "fixture-local-operator";
const OLD: &str = "fixture-provider-credential-1";
const NEW: &str = "fixture-provider-credential-2";
const ROUTE: &str = "/api/v1/admin/model-credential/rotate";

#[derive(Default)]
struct MemoryVault(Mutex<BTreeMap<String, Zeroizing<String>>>);

impl Vault for MemoryVault {
    fn load(&self, version: &str) -> io::Result<Option<Zeroizing<String>>> {
        Ok(self.0.lock().unwrap().get(version).cloned())
    }

    fn save(&self, version: &str, key: &str) -> io::Result<()> {
        self.0
            .lock()
            .unwrap()
            .insert(version.into(), Zeroizing::new(key.to_owned()));
        Ok(())
    }

    fn remove(&self, version: &str) -> io::Result<()> {
        self.0.lock().unwrap().remove(version);
        Ok(())
    }
}

#[derive(Clone)]
struct Model {
    seen: mpsc::UnboundedSender<(String, String)>,
    release: Arc<Notify>,
}

async fn complete(
    State(model): State<Model>,
    headers: HeaderMap,
    Json(input): Json<Value>,
) -> impl IntoResponse {
    let latest = input["messages"].as_array().unwrap().last().unwrap()["content"]
        .as_str()
        .unwrap();
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    if !matches!(auth.strip_prefix("Bearer "), Some(OLD | NEW)) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    model
        .seen
        .send((latest.to_owned(), auth.to_owned()))
        .unwrap();
    if latest == "hold-first" {
        model.release.notified().await;
    }
    Json(json!({
        "choices":[{"message":{"role":"assistant","content":"ack"}, "finish_reason":"stop"}],
        "usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}
    }))
    .into_response()
}

#[tokio::test]
#[ignore = "v1 持久 Turn 已删除；mock 不执行 Turn，原用例等待 V2 宿主接入"]
async fn real_dispatch_keeps_old_queue_pins_and_recovers_exact_receipts_after_restart() {
    let directory = tempfile::tempdir().unwrap();
    let vault = Arc::new(MemoryVault::default());
    let (seen, mut events) = mpsc::unbounded_channel();
    let release = Arc::new(Notify::new());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider =
        LoopbackModelProvider::new(listener.local_addr().unwrap(), "fixture", None).unwrap();
    let model = Model {
        seen,
        release: release.clone(),
    };
    let model_task = tokio::spawn(async {
        axum::serve(
            listener,
            Router::new()
                .route("/v1/chat/completions", post(complete))
                .with_state(model),
        )
        .await
        .unwrap();
    });
    let (address, stop, running, credentials) =
        start(directory.path(), provider.clone(), vault.clone()).await;
    let without_version = json!({"request_id":"missing-version","idempotency_key":"missing-version","credential":OLD});
    assert_eq!(
        request(address, "POST", ROUTE, "", &without_version)
            .await
            .0,
        400
    );
    let invalid = json!({"request_id":"invalid","idempotency_key":"invalid",
        "expected_version":null,"credential":"wrong-key"});
    assert_eq!(request(address, "POST", ROUTE, "", &invalid).await.0, 422);
    assert_eq!(
        request(
            address,
            "POST",
            ROUTE,
            "Origin: http://127.0.0.1\r\n",
            &invalid
        )
        .await
        .0,
        403
    );
    assert!(credentials.active().unwrap().is_none());
    let (old_version, old_replay) = rotate(address, "old", None, OLD).await;
    assert_seen(&mut events, "OK", OLD).await;
    assert_eq!(
        request(
            address,
            "POST",
            "/api/v1/sessions",
            "",
            &json!({"session_id":"rotation"})
        )
        .await
        .0,
        201
    );
    submit(address, "hold-first").await;
    assert_seen(&mut events, "hold-first", OLD).await;
    submit(address, "queued-before-rotation").await;
    let (new_version, _) = rotate(address, "new", Some(&old_version), NEW).await;
    assert_seen(&mut events, "OK", NEW).await;
    let database = directory.path().join("db/codeagent.sqlite");
    submit(address, "queued-after-rotation").await;
    assert_eq!(
        credentials
            .store
            .turn_model_credential("rotation-turn-2", credentials.scope())
            .unwrap()
            .as_deref(),
        Some(old_version.as_str())
    );
    let restarted = ModelCredentials::with_vault(
        credentials.store.clone(),
        provider.clone(),
        credentials._instance_lock.clone(),
        vault.clone(),
    );
    assert_eq!(
        restarted
            .bearer("rotation-turn-2".into())
            .await
            .unwrap()
            .unwrap()
            .expose(),
        format!("Bearer {OLD}")
    );
    assert_eq!(
        restarted
            .bearer("rotation-turn-3".into())
            .await
            .unwrap()
            .unwrap()
            .expose(),
        format!("Bearer {NEW}")
    );
    drop(restarted);
    credentials.cleanup().unwrap();
    assert!(vault.load(&old_version).unwrap().is_some());
    release.notify_one();
    assert_seen(&mut events, "queued-before-rotation", OLD).await;
    assert_seen(&mut events, "queued-after-rotation", NEW).await;
    wait_completed(&credentials.store, "rotation-turn-3").await;
    credentials.cleanup().unwrap();
    assert!(vault.load(&old_version).unwrap().is_none());
    assert!(vault.load(&new_version).unwrap().is_some());
    drop(credentials);
    stop.send(()).unwrap();
    running.await.unwrap().unwrap();

    let (address, stop, running, credentials) =
        start(directory.path(), provider, vault.clone()).await;
    let (status, historical) = request(address, "POST", ROUTE, "", &old_replay).await;
    assert_eq!(status, 202);
    assert_eq!(historical["version"], old_version);
    assert_eq!(credentials.active().unwrap(), Some(new_version.clone()));
    vault.remove(&new_version).unwrap();
    assert!(matches!(
        credentials.bearer("rotation-turn-3".into()).await,
        Err(ErrorCategory::PermissionDenied)
    ));
    drop(credentials);
    stop.send(()).unwrap();
    running.await.unwrap().unwrap();
    for file in [database, directory.path().join("db/codeagent.sqlite-wal")] {
        let Ok(bytes) = std::fs::read(file) else {
            continue;
        };
        assert!(!bytes.windows(OLD.len()).any(|part| part == OLD.as_bytes()));
        assert!(!bytes.windows(NEW.len()).any(|part| part == NEW.as_bytes()));
    }
    model_task.abort();
}

#[tokio::test]
async fn failed_sqlite_commit_keeps_the_active_key_and_can_reuse_the_staged_key() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("credential.sqlite");
    let store = SqliteStore::open(&database).unwrap();
    let vault = Arc::new(MemoryVault::default());
    let provider =
        LoopbackModelProvider::new("127.0.0.1:8765".parse().unwrap(), "fixture", None).unwrap();
    let mut runtime = BuiltinRuntime::new();
    let probe = mounted_probe(&mut runtime, provider.clone()).await;
    let credentials = ModelCredentials::with_vault(
        store,
        provider,
        Arc::new(tempfile::tempfile().unwrap()),
        vault.clone(),
    );
    let command = |name: &str, expected_version| http::Command {
        request_id: name.into(),
        idempotency_key: name.into(),
        expected_version,
        actor: "launcher:local-user".into(),
    };
    let base = command("old", None);
    let proof = credentials
        .prepare(&base, Zeroizing::new(OLD.into()), probe.clone())
        .unwrap();
    let old = credentials.confirm(&base, &proof).unwrap();
    let rotation = command("new", Some(old.clone()));
    let proof = credentials
        .prepare(&rotation, Zeroizing::new(NEW.into()), probe)
        .unwrap();

    // 无后台运行的独立库用于事务故障注入，避免第二写连接绕过服务的 WAL 协调器。
    let faults = rusqlite::Connection::open(&database).unwrap();
    faults
        .execute_batch(
            "CREATE TABLE model_test_key(id INTEGER PRIMARY KEY);
         CREATE TABLE model_test_commit(id INTEGER REFERENCES model_test_key(id)
             DEFERRABLE INITIALLY DEFERRED);
         CREATE TRIGGER model_test_fault AFTER INSERT ON audit_records
         WHEN NEW.action='model_credential.rotate' BEGIN
             INSERT INTO model_test_commit VALUES(1);
         END;",
        )
        .unwrap();
    assert!(matches!(
        credentials.confirm(&rotation, &proof),
        Err(Failure::Conflict)
    ));
    assert_eq!(credentials.active().unwrap(), Some(old));
    let saved: String = faults
        .query_row(
            "SELECT version FROM model_credential_versions WHERE state='staged'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(vault.load(&saved).unwrap().unwrap().as_str(), NEW);
    faults
        .execute_batch("DROP TRIGGER model_test_fault")
        .unwrap();
    assert_eq!(credentials.confirm(&rotation, &proof).unwrap(), saved);
    assert_eq!(credentials.active().unwrap(), Some(saved));
    runtime.shutdown().await.unwrap();
}

async fn mounted_probe(
    runtime: &mut BuiltinRuntime,
    provider: LoopbackModelProvider,
) -> LoopbackModelProbe {
    runtime
        .mount_service::<_, LoopbackModelService>(LoopbackModelPlugin, provider)
        .await
        .unwrap()
        .probe_handle()
}

async fn start(
    path: &Path,
    provider: LoopbackModelProvider,
    vault: Arc<MemoryVault>,
) -> (
    SocketAddr,
    oneshot::Sender<()>,
    tokio::task::JoinHandle<io::Result<()>>,
    Arc<ModelCredentials>,
) {
    let mut service = LocalService::open(path, "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let addr = service.local_addr().unwrap();
    let credentials = Arc::new(ModelCredentials::with_vault(
        service.state.storage.clone().unwrap(),
        provider.clone(),
        service.instance_lock.clone(),
        vault,
    ));
    service.state.model_credentials = Some(credentials.clone());
    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(service.serve_with_loopback_model(
        provider,
        ArtifactGateway::default(),
        None,
        async {
            let _ = stopped.await;
        },
    ));
    (addr, stop, running, credentials)
}

async fn rotate(
    addr: SocketAddr,
    name: &str,
    expected: Option<&str>,
    key: &str,
) -> (String, Value) {
    let confirmation = prepare(addr, name, expected, key).await;
    let (status, response) = request(addr, "POST", ROUTE, "", &confirmation).await;
    assert_eq!(status, 202, "{response}");
    (
        response["version"].as_str().unwrap().to_owned(),
        confirmation,
    )
}

async fn prepare(addr: SocketAddr, name: &str, expected: Option<&str>, key: &str) -> Value {
    let mut preview = json!({"request_id":name,"idempotency_key":name,"expected_version":expected,"credential":key});
    let (status, response) = request(addr, "POST", ROUTE, "", &preview).await;
    assert_eq!(status, 202, "{response}");
    assert!(!response.to_string().contains(key));
    preview.as_object_mut().unwrap().remove("credential");
    preview["confirmation_token"] = response["confirmation_token"].clone();
    preview
}

async fn submit(addr: SocketAddr, content: &str) {
    let (status, response) = request(addr, "POST", "/api/v1/sessions/rotation/turns", "", &json!({
        "request_id":content, "idempotency_key":content, "input":content, "client_capabilities":[]
    })).await;
    assert_eq!(status, 202, "{response}");
}

async fn assert_seen(rx: &mut mpsc::UnboundedReceiver<(String, String)>, content: &str, key: &str) {
    assert_eq!(
        timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap(),
        (content.to_owned(), format!("Bearer {key}")),
    );
}

async fn wait_completed(store: &SqliteStore, id: &str) {
    timeout(Duration::from_secs(5), async {
        loop {
            if store.load_turn(id).unwrap().unwrap().state == "Completed" {
                return;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();
}

async fn request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    extra: &str,
    body: &Value,
) -> (u16, Value) {
    let mut socket = TcpStream::connect(addr).await.unwrap();
    let bytes = body.to_string();
    socket.write_all(format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {AUTH}\r\nContent-Type: application/json\r\nConnection: close\r\n{extra}Content-Length: {}\r\n\r\n{bytes}",
        bytes.len(),
    ).as_bytes()).await.unwrap();
    let mut response = String::new();
    timeout(Duration::from_secs(6), socket.read_to_string(&mut response))
        .await
        .unwrap()
        .unwrap();
    let (headers, body) = response.split_once("\r\n\r\n").unwrap();
    let status = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, serde_json::from_str(body).unwrap_or(Value::Null))
}

#[test]
fn model_bearer_takes_the_zeroizing_secret_allocation_without_an_http_header_copy() {
    let value = Zeroizing::new(String::from("Bearer fixture-only"));
    let allocation = value.as_ptr();
    let bearer = core_contracts::ModelBearer::from_secret(value);
    assert_eq!(allocation, bearer.expose().as_ptr());
}
