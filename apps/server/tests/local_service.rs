//! 使用真实回环连接验证本机服务的启动边界和实例锁。

use core_bootstrap::LocalService;
#[path = "local_service/hot_profile.rs"]
mod hot_profile;
use std::{net::SocketAddr, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::oneshot,
    time::timeout,
};

const TOKEN: &str = "local-service-test-token";

#[path = "local_service/approval_renewal_candidates.rs"]
mod approval_renewal_candidates;
#[path = "local_service/artifact.rs"]
mod artifact;
#[path = "local_service/browser_issuance.rs"]
mod browser_issuance;
#[path = "local_service/builtin_execution.rs"]
mod builtin_execution;
#[path = "local_service/builtin_persistence.rs"]
mod builtin_persistence;
#[path = "local_service/builtin_persistence_stop.rs"]
mod builtin_persistence_stop;
#[path = "local_service/desktop_notification_status.rs"]
mod desktop_notification_status;
#[path = "local_service/event_delivery.rs"]
mod event_delivery;
#[path = "local_service/http_plugins.rs"]
mod http_plugins;
#[path = "local_service/late_recovery.rs"]
mod late_recovery;
#[path = "local_service/manual_health.rs"]
mod manual_health;
#[path = "local_service/notifications.rs"]
mod notifications;
#[path = "local_service/operator_maintenance.rs"]
mod operator_maintenance;
#[path = "local_service/profile_operator.rs"]
mod profile_operator;
#[path = "local_service/session_recovery.rs"]
mod session_recovery;
#[path = "local_service/session_retention.rs"]
mod session_retention;
#[path = "local_service/wasi_tool.rs"]
mod wasi_tool;

fn loopback() -> SocketAddr {
    "127.0.0.1:0".parse().unwrap()
}

async fn get(addr: SocketAddr, uri: &str, headers: &str) -> String {
    request(addr, "GET", uri, headers, "").await
}

async fn request(addr: SocketAddr, method: &str, uri: &str, headers: &str, body: &str) -> String {
    let mut io = TcpStream::connect(addr).await.unwrap();
    let request = format!(
        "{method} {uri} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n{body}",
        body.len()
    );
    io.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    timeout(Duration::from_secs(5), io.read_to_string(&mut response))
        .await
        .unwrap()
        .unwrap();
    response
}

#[tokio::test]
async fn local_listener_requires_bearer_and_rejects_foreign_origin() {
    let directory = tempfile::tempdir().unwrap();
    let service = LocalService::open(directory.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let addr = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let serve = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let authorized = format!("Authorization: Bearer {TOKEN}\r\n");
    assert!(get(addr, "/health", "").await.starts_with("HTTP/1.1 200"));
    assert!(
        get(addr, "/api/v1/capabilities", "")
            .await
            .starts_with("HTTP/1.1 401")
    );
    assert!(
        get(addr, "/api/v1/capabilities", &authorized)
            .await
            .starts_with("HTTP/1.1 200")
    );
    let foreign = format!("{authorized}Origin: http://example.invalid\r\n");
    assert!(
        get(addr, "/api/v1/capabilities", &foreign)
            .await
            .starts_with("HTTP/1.1 403")
    );
    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), serve)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn non_loopback_is_rejected_and_instance_lock_is_held_until_stop() {
    let directory = tempfile::tempdir().unwrap();
    assert!(
        LocalService::open(directory.path(), "0.0.0.0:0".parse().unwrap(), TOKEN)
            .await
            .is_err()
    );
    assert!(
        LocalService::open(directory.path(), loopback(), "")
            .await
            .is_err()
    );
    let first = LocalService::open(directory.path(), loopback(), TOKEN)
        .await
        .unwrap();
    assert!(
        LocalService::open(directory.path(), loopback(), TOKEN)
            .await
            .is_err()
    );
    first.serve_until(async {}).await.unwrap();
    assert!(
        LocalService::open(directory.path(), loopback(), TOKEN)
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn shutdown_closes_an_idle_event_stream_and_captures_a_snapshot() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("db").join("codeagent.sqlite");
    std::fs::create_dir_all(database.parent().unwrap()).unwrap();
    let store = codeagent_plugin_session_management::storage::SqliteStore::open(&database).unwrap();
    let now = "2026-11-22T00:00:00Z";
    store
        .create_workspace("w", "local-user", ".", "local", now)
        .unwrap();
    store
        .create_session("open", "w", "cfg", "2027-02-20T00:00:00Z", now)
        .unwrap();
    drop(store);

    let service = LocalService::open(directory.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let addr = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let serve = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let mut io = TcpStream::connect(addr).await.unwrap();
    let request = format!(
        "GET /api/v1/event?session_id=open HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {TOKEN}\r\n\r\n"
    );
    io.write_all(request.as_bytes()).await.unwrap();
    let mut response = [0; 512];
    let count = timeout(Duration::from_secs(5), io.read(&mut response))
        .await
        .unwrap()
        .unwrap();
    let response = String::from_utf8_lossy(&response[..count]);
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), serve)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let saved = codeagent_plugin_session_management::storage::SqliteStore::open(database)
        .unwrap()
        .latest_compatible_snapshot("open", "v1")
        .unwrap()
        .unwrap();
    assert_eq!(saved.last_sequence, 0);
}

#[tokio::test]
async fn cancelling_the_service_future_closes_accepted_streams() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("db").join("codeagent.sqlite");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let store = codeagent_plugin_session_management::storage::SqliteStore::open(path).unwrap();
    let now = "2026-11-22T00:00:00Z";
    store
        .create_workspace("w", "local-user", ".", "local", now)
        .unwrap();
    store
        .create_session("open", "w", "cfg", "2027-02-20T00:00:00Z", now)
        .unwrap();
    drop(store);
    let service = LocalService::open(directory.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let addr = service.local_addr().unwrap();
    let running = tokio::spawn(service.serve_until(std::future::pending()));
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream.write_all(format!("GET /api/v1/event?session_id=open HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {TOKEN}\r\n\r\n").as_bytes()).await.unwrap();
    let mut buffer = [0; 512];
    let size = timeout(Duration::from_secs(2), stream.read(&mut buffer))
        .await
        .unwrap()
        .unwrap();
    let response = String::from_utf8_lossy(&buffer[..size]);
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    running.abort();
    assert!(running.await.unwrap_err().is_cancelled());
    let mut tail = Vec::new();
    timeout(Duration::from_secs(2), stream.read_to_end(&mut tail))
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn transport_profile_is_applied_to_read_endpoints_and_advertised_capabilities() {
    let directory = tempfile::tempdir().unwrap();
    let profile = codeagent_plugin_configuration_and_feature_flags::Profile::from_yaml(
        "test",
        "transport:\n  sse: false\n",
    )
    .unwrap();
    let service = LocalService::open_with_profile(directory.path(), loopback(), TOKEN, &profile)
        .await
        .unwrap();
    let addr = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let serve = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let authorized = format!("Authorization: Bearer {TOKEN}\r\n");
    let capabilities = get(addr, "/api/v1/capabilities", &authorized).await;
    assert!(capabilities.starts_with("HTTP/1.1 200"));
    assert!(!capabilities.contains("\"sse\""));
    assert!(capabilities.contains("\"websocket\""));
    let response = get(addr, "/api/v1/event", &authorized).await;
    assert!(response.starts_with("HTTP/1.1 404"));
    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), serve)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn write_rate_limit_uses_profile_and_returns_retry_after() {
    let directory = tempfile::tempdir().unwrap();
    let profile = codeagent_plugin_configuration_and_feature_flags::Profile::from_yaml(
        "test",
        "rate_limit:\n  token_bucket_capacity: 1\n  token_bucket_refill_per_second: 1\n",
    )
    .unwrap();
    let service = LocalService::open_with_profile(directory.path(), loopback(), TOKEN, &profile)
        .await
        .unwrap();
    let addr = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let serve = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let authorized = format!("Authorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\n");
    let first = request(
        addr,
        "POST",
        "/api/v1/sessions",
        &authorized,
        r#"{"session_id":"first"}"#,
    )
    .await;
    assert!(first.starts_with("HTTP/1.1 201"));
    let database =
        rusqlite::Connection::open(directory.path().join("db/codeagent.sqlite")).unwrap();
    database.execute_batch("BEGIN IMMEDIATE").unwrap();
    let second = timeout(
        Duration::from_secs(2),
        request(
            addr,
            "POST",
            "/api/v1/sessions/first/archive",
            &authorized,
            "{}",
        ),
    )
    .await
    .expect("rate-limit response must not wait for the SQLite writer");
    assert!(second.starts_with("HTTP/1.1 429"));
    assert!(second.contains("retry-after: 1"));
    assert!(second.contains("\"code\":\"rate_limited\""));
    database.execute_batch("ROLLBACK").unwrap();
    let retained: (String, String, String, String, i64) = timeout(Duration::from_secs(5), async {
        loop {
            let row = database.query_row(
                "SELECT subject_id, session_id, resource, decision, length(details_digest)
                 FROM audit_records WHERE action='rate_limit.reject'",
                [],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            );
            match row {
                Ok(row) => break row,
                Err(rusqlite::Error::QueryReturnedNoRows) => {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Err(error) => panic!("could not read rate-limit audit: {error}"),
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(
        retained,
        (
            "local-user".into(),
            "first".into(),
            "http".into(),
            "denied".into(),
            64
        )
    );
    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), serve)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn web_shell_is_same_origin_and_api_still_requires_a_credential() {
    let directory = tempfile::tempdir().unwrap();
    let service = LocalService::open(directory.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let addr = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let serve = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let page = get(addr, "/ui", "").await;
    assert!(page.starts_with("HTTP/1.1 200"));
    assert!(page.contains("content-security-policy:"));
    assert!(page.contains("CodeAgent"));
    let script = get(addr, "/ui/main.mjs", "").await;
    assert!(script.starts_with("HTTP/1.1 200"));
    assert!(script.contains("content-type: text/javascript"));
    let commands = get(addr, "/ui/commands.mjs", "").await;
    assert!(commands.starts_with("HTTP/1.1 200"));
    assert!(commands.contains("content-type: text/javascript"));
    let prompt_activity = get(addr, "/ui/prompt-activity.mjs", "").await;
    assert!(prompt_activity.starts_with("HTTP/1.1 200"));
    assert!(prompt_activity.contains("content-type: text/javascript"));
    assert!(
        get(addr, "/ui/api.mjs", "Origin: http://example.invalid\r\n")
            .await
            .starts_with("HTTP/1.1 403")
    );
    assert!(
        get(addr, "/api/v1/status", "")
            .await
            .starts_with("HTTP/1.1 401")
    );
    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), serve)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn unavailable_port_does_not_restore_or_start_a_durable_turn() {
    let directory = tempfile::tempdir().unwrap();
    let store = queued_turn_store(directory.path());
    let before = store.event_head("queued").unwrap().unwrap();
    let busy = tokio::net::TcpListener::bind(loopback()).await.unwrap();
    assert!(
        LocalService::open(directory.path(), busy.local_addr().unwrap(), TOKEN)
            .await
            .is_err()
    );
    assert_eq!(store.event_head("queued").unwrap(), Some(before));
    let status = core_bootstrap::StatusFile::new(directory.path())
        .read()
        .unwrap()
        .unwrap();
    assert_eq!(
        status.reason_code,
        core_bootstrap::ReasonCode::ListenerUnavailable
    );
}

#[tokio::test]
async fn failed_launcher_credentials_preserve_the_unstarted_turn() {
    let directory = tempfile::tempdir().unwrap();
    let store = queued_turn_store(directory.path());
    let before = store.event_head("queued").unwrap();
    let before_turn = store.load_turn("queued-turn-1").unwrap().unwrap();
    assert_eq!(before_turn.state, "Admitted");

    let result = LocalService::open_with_launcher(
        directory.path(),
        loopback(),
        TOKEN,
        &codeagent_plugin_configuration_and_feature_flags::Profile::default(),
        codeagent_plugin_extension_management::TrustedKeyRing::default(),
        |service| {
            assert_ne!(service.local_addr()?.port(), 0);
            assert!(service.device_credentials().is_some());
            Err(std::io::Error::other("fixture credential write failed"))
        },
    )
    .await;
    assert_eq!(
        result.err().unwrap().to_string(),
        "fixture credential write failed"
    );
    assert_eq!(store.event_head("queued").unwrap(), before);
    let after_turn = store.load_turn("queued-turn-1").unwrap().unwrap();
    assert_eq!(after_turn.state, before_turn.state);
    assert_eq!(after_turn.state_version, before_turn.state_version);

    let status = core_bootstrap::StatusFile::new(directory.path())
        .read()
        .unwrap()
        .unwrap();
    assert_eq!(
        status.reason_code,
        core_bootstrap::ReasonCode::InvalidCredential
    );
    let _restarted = LocalService::open(directory.path(), loopback(), TOKEN)
        .await
        .unwrap();
    assert_eq!(
        store.load_turn("queued-turn-1").unwrap().unwrap().state,
        "Running"
    );
}

fn queued_turn_store(
    directory: &std::path::Path,
) -> codeagent_plugin_session_management::storage::SqliteStore {
    let path = directory.join("db").join("codeagent.sqlite");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let store = codeagent_plugin_session_management::storage::SqliteStore::open(&path).unwrap();
    let timestamp = "2026-11-22T00:00:00Z";
    store
        .create_workspace("w", "u", ".", "local", timestamp)
        .unwrap();
    store
        .create_session("queued", "w", "cfg", "2027-02-20T00:00:00Z", timestamp)
        .unwrap();
    store
        .create_branch("b", "queued", None, "genesis", "cfg", "{}", timestamp)
        .unwrap();
    store
        .admit_local_turn(
            codeagent_plugin_session_management::storage::MessageTurnAdmission {
                turn_id: "queued-turn-1",
                session_id: "queued",
                branch_id: "b",
                input_message_id: "input",
                config_snapshot_id: "cfg",
                plugin_versions_json: "{}",
                secret_reference_versions_json: "{}",
                budget_snapshot_json: "{}",
                queue_entry_id: "queue-queued-turn-1",
                request_id: "request",
                idempotency_key: "key",
                input_reference: "input",
                role: "user",
                content_json: Some("hello"),
                content_digest: "digest",
                now: timestamp,
            },
            codeagent_plugin_session_management::storage::TurnVersion {
                state: "Admitted",
                version: 1,
            },
            "{}",
            None,
        )
        .unwrap();
    store
}

#[tokio::test]
async fn runtime_prepare_failure_never_publishes_ready_or_advances_pending_turn() {
    let directory = tempfile::tempdir().unwrap();
    let store = queued_turn_store(directory.path());
    let previous = store.load_turn("queued-turn-1").unwrap().unwrap();
    let opened = LocalService::open_with_runtime(
        directory.path(),
        loopback(),
        TOKEN,
        &codeagent_plugin_configuration_and_feature_flags::Profile::default(),
        codeagent_plugin_extension_management::TrustedKeyRing::default(),
        async |_: &mut LocalService| {
            Err(std::io::Error::other(
                "injected runtime preparation failure",
            ))
        },
        |_| panic!("运行时准备失败后不得签发凭据"),
    )
    .await;

    assert!(opened.is_err());
    assert_eq!(store.load_turn("queued-turn-1").unwrap().unwrap(), previous);
    let status = core_bootstrap::StatusFile::new(directory.path())
        .read()
        .unwrap()
        .unwrap();
    assert_eq!(
        status.reason_code,
        core_bootstrap::ReasonCode::RuntimeUnavailable
    );
    assert!(status.last_successful_start.is_none());
}

#[tokio::test]
async fn occupied_artifact_directory_never_publishes_ready_or_advances_pending_turn() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("private-data");
    codeagent_plugin_session_management::storage::create_private_managed_directory(&data).unwrap();
    let store = queued_turn_store(&data);
    let previous = store.load_turn("queued-turn-1").unwrap().unwrap();
    std::fs::write(data.join("artifacts"), b"occupied").unwrap();
    let mut profile = codeagent_plugin_configuration_and_feature_flags::Profile::default();
    profile.runtime.artifact_tool_enabled = true;

    let opened = LocalService::open_with_profile(&data, loopback(), TOKEN, &profile).await;
    assert!(opened.is_err());
    assert_eq!(store.load_turn("queued-turn-1").unwrap().unwrap(), previous);
    let status = core_bootstrap::StatusFile::new(&data)
        .read()
        .unwrap()
        .unwrap();
    assert_eq!(
        status.reason_code,
        core_bootstrap::ReasonCode::StorageUnavailable
    );
    assert!(status.last_successful_start.is_none());
}

#[tokio::test]
async fn invalid_snapshot_enters_diagnostic_maintenance_without_accepting_writes() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("db").join("codeagent.sqlite");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let store = codeagent_plugin_session_management::storage::SqliteStore::open(path).unwrap();
    let now = "2026-11-22T00:00:00Z";
    store.create_workspace("w", "u", ".", "local", now).unwrap();
    store
        .create_session("broken", "w", "cfg", "2027-02-20T00:00:00Z", now)
        .unwrap();
    store
        .save_snapshot("unsupported", "broken", 0, "{}", "digest", "future", now)
        .unwrap();
    drop(store);

    let service = LocalService::open(directory.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let status = core_bootstrap::StatusFile::new(directory.path())
        .read()
        .unwrap()
        .unwrap();
    assert_eq!(status.state, core_bootstrap::ServiceState::Maintenance);
    let addr = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let serve = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let authorized = format!("Authorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\n");
    assert!(
        get(addr, "/api/v1/status", &authorized)
            .await
            .contains("\"status\":\"maintenance\"")
    );
    assert!(
        get(addr, "/api/v1/recovery", &authorized)
            .await
            .contains("RecoveryError")
    );
    assert!(
        request(
            addr,
            "POST",
            "/api/v1/sessions",
            &authorized,
            r#"{"session_id":"blocked"}"#
        )
        .await
        .starts_with("HTTP/1.1 503")
    );
    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), serve)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[test]
fn invalid_profile_publishes_a_sanitized_startup_result() {
    let directory = tempfile::tempdir().unwrap();
    let invalid = directory.path().join("profile.yaml");
    std::fs::write(&invalid, "unmodeled_secret: config-sensitive-text\n").unwrap();
    let failed = std::process::Command::new(env!("CARGO_BIN_EXE_codeagent-server"))
        .args([
            "--data-dir",
            directory.path().to_str().unwrap(),
            "--profile",
            invalid.to_str().unwrap(),
        ])
        .env("CODEAGENT_BEARER_TOKEN", TOKEN)
        .output()
        .unwrap();
    assert!(!failed.status.success());
    let status = core_bootstrap::StatusFile::new(directory.path())
        .read()
        .unwrap()
        .unwrap();
    assert_eq!(
        status.reason_code,
        core_bootstrap::ReasonCode::InvalidConfiguration
    );
    let content = std::fs::read_to_string(directory.path().join("service-status.json")).unwrap();
    assert!(!content.contains("config-sensitive-text"));
}

#[tokio::test]
async fn corrupt_database_recovers_to_read_only_maintenance_without_overwriting_it() {
    use codeagent_plugin_session_management::storage::SqliteStore;
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("db/codeagent.sqlite");
    let bundle = directory.path().join("backups/daily-2026-11-20");
    std::fs::create_dir_all(database.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&bundle).unwrap();
    let source = directory.path().join("fixture.sqlite");
    let db = SqliteStore::open(&source).unwrap();
    let now = "2026-11-20T03:00:00Z";
    db.create_workspace("w", "local-user", ".", "local", now)
        .unwrap();
    db.create_session("recoverable", "w", "cfg", "2027-02-20T00:00:00Z", now)
        .unwrap();
    db.append_event(
        "event-1",
        "recoverable",
        None,
        "KnownFact",
        1,
        Some("{}"),
        "digest",
        None,
        now,
    )
    .unwrap();
    drop(db);
    SqliteStore::create_recoverable_file_backup(
        &source,
        bundle.join("database.sqlite"),
        "v1",
        || false,
    )
    .unwrap()
    .write_json(bundle.join("manifest.json"))
    .unwrap();
    let corrupt = b"not a SQLite database";
    std::fs::write(&database, corrupt).unwrap();
    let service = LocalService::open(directory.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let addr = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let authorized = format!("Authorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\n");
    assert!(
        get(addr, "/api/v1/status", &authorized)
            .await
            .contains("\"status\":\"maintenance\"")
    );
    assert!(
        get(addr, "/api/v1/sessions/recoverable/events", &authorized)
            .await
            .contains("KnownFact")
    );
    assert!(
        request(
            addr,
            "POST",
            "/api/v1/sessions",
            &authorized,
            r#"{"session_id":"blocked"}"#
        )
        .await
        .starts_with("HTTP/1.1 503")
    );
    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), running)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(std::fs::read(database).unwrap(), corrupt);
}

#[tokio::test]
async fn orphaned_queue_reports_recovery_error_in_maintenance() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("db").join("codeagent.sqlite");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let store = codeagent_plugin_session_management::storage::SqliteStore::open(path).unwrap();
    let now = "2026-11-22T00:00:00Z";
    store.create_workspace("w", "u", ".", "local", now).unwrap();
    store
        .create_session("orphan", "w", "cfg", "2027-02-20T00:00:00Z", now)
        .unwrap();
    store
        .admit_queue_entry("orphan", "q", "r", "key", "no-turn", now)
        .unwrap();
    drop(store);
    let service = LocalService::open_with_launcher(
        directory.path(),
        loopback(),
        TOKEN,
        &codeagent_plugin_configuration_and_feature_flags::Profile::default(),
        codeagent_plugin_extension_management::TrustedKeyRing::default(),
        |service| {
            assert!(service.device_credentials().is_none());
            Ok(())
        },
    )
    .await
    .unwrap();
    let addr = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let serve = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let authorized = format!("Authorization: Bearer {TOKEN}\r\n");
    assert!(
        get(addr, "/api/v1/status", &authorized)
            .await
            .contains("\"status\":\"maintenance\"")
    );
    let recovery = get(addr, "/api/v1/recovery", &authorized).await;
    assert!(recovery.contains("\"state\":\"RecoveryError\""));
    assert!(recovery.contains("\"issues\":1"));
    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), serve)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

struct NoTools;

impl codeagent_plugin_agent_runtime::v1::agent_loop::KernelTextGateway for NoTools {
    async fn invoke(
        &self,
        _: &codeagent_plugin_agent_runtime::v1::agent_loop::TextToolCall,
        _: Option<&core_contracts::ApprovalId>,
        _: core_contracts::CallContext,
    ) -> Result<
        codeagent_plugin_agent_runtime::v1::agent_loop::TextToolOutcome,
        core_contracts::ErrorCategory,
    > {
        panic!("the configured text-only provider must not request tools")
    }
}

#[tokio::test]
async fn live_local_service_completes_a_turn_with_the_configured_loopback_model() {
    use axum::{Json, Router, routing::post};
    let model_socket = tokio::net::TcpListener::bind(loopback()).await.unwrap();
    let model_addr = model_socket.local_addr().unwrap();
    let entered_model = std::sync::Arc::new(tokio::sync::Notify::new());
    let release_model = std::sync::Arc::new(tokio::sync::Notify::new());
    let model = Router::new().route("/v1/chat/completions", post({
        let entered_model = entered_model.clone();
        let release_model = release_model.clone();
        move |Json(input): Json<serde_json::Value>| {
            let entered_model = entered_model.clone();
            let release_model = release_model.clone();
            async move {
        assert_eq!(input["model"], "test-model");
        assert_eq!(input["messages"][0]["content"], "hello");
        assert!(input.get("tools").is_none());
        // 保持请求活动，便于测试通过 Cordis 发布的句柄取得实际 RunId。
        entered_model.notify_one();
        release_model.notified().await;
        Json(serde_json::json!({
            "choices": [{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"hello from model"}}],
            "usage":{"prompt_tokens":2,"completion_tokens":3,"total_tokens":5}
        }))
            }
        }
    }));
    let upstream = tokio::spawn(async move { axum::serve(model_socket, model).await.unwrap() });
    let directory = tempfile::tempdir().unwrap();
    let service = LocalService::open(directory.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let agent_runtime = service.agent_runtime().unwrap();
    let addr = service.local_addr().unwrap();
    let provider = codeagent_plugin_model_providers::LoopbackModelProvider::new(
        model_addr,
        "test-model",
        None,
    )
    .unwrap();
    let (stop, stopped) = oneshot::channel();
    let serve = tokio::spawn(service.serve_with_model(provider, NoTools, async {
        let _ = stopped.await;
    }));
    let authorized = format!("Authorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\n");
    let session = request(
        addr,
        "POST",
        "/api/v1/sessions",
        &authorized,
        r#"{"session_id":"model"}"#,
    )
    .await;
    assert!(session.starts_with("HTTP/1.1 201"));
    let receipts = request(
        addr,
        "POST",
        "/api/v1/sessions/model/turns",
        &authorized,
        r#"{"request_id":"r","idempotency_key":"k","input":"hello","client_capabilities":[]}"#,
    )
    .await;
    assert!(receipts.starts_with("HTTP/1.1 202"));
    timeout(Duration::from_secs(5), entered_model.notified())
        .await
        .unwrap();
    let handle = agent_runtime.persistent_handle(&"model".into()).unwrap();
    let run_id = handle.status().active_run.unwrap();
    release_model.notify_one();
    timeout(Duration::from_secs(5), async {
        loop {
            let events = get(addr, "/api/v1/sessions/model/events", &authorized).await;
            if events.contains("TurnCompleted") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();
    // HTTP 已提交持久回复，同一 Cordis 实例也必须提供这次执行的 Run 报告。
    let report = timeout(Duration::from_secs(5), handle.wait_run(run_id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(report.reply.as_deref(), Some("hello from model"));
    assert!(report.safe_exit);
    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), serve)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    upstream.abort();
    let database =
        rusqlite::Connection::open(directory.path().join("db/codeagent.sqlite")).unwrap();
    let stored: String = database
        .query_row(
            "SELECT content_json FROM messages WHERE session_id = 'model' AND role = 'assistant'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(stored, r#""hello from model""#);
    let observation: (String, String, String, i64) = database
        .query_row(
            "SELECT i.kind, i.phase, i.side_effect_state, length(i.request_digest)
         FROM invocations i JOIN turns t USING(turn_id) WHERE t.session_id = 'model'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(
        observation,
        ("TextProvider".into(), "Completed".into(), "None".into(), 64)
    );
    let kinds = database
        .prepare("SELECT event_type FROM events WHERE session_id = 'model' ORDER BY sequence")
        .unwrap()
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert!(kinds.ends_with(&[
        "ProviderCallStarted".into(),
        "ProviderCallFinished".into(),
        "TurnCompleted".into(),
    ]));
}

#[path = "local_service/devices.rs"]
mod devices;
#[path = "local_service/session_deletion.rs"]
mod session_deletion;
#[path = "local_service/session_export.rs"]
mod session_export;

#[path = "local_service/plugins.rs"]
mod plugins;
