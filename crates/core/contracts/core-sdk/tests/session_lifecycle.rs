//! 使用真实本机服务验证 Rust SDK 和 CLI 的会话管理。

use codeagent_plugin_session_management::storage::SqliteStore;
use core_bootstrap::LocalService;
use core_contracts::{CreateSession, EventCursor, SessionId};
use core_sdk::{Client, ClientError, SessionLifecycleCommand};
use serde_json::Value;
use std::{fs, net::SocketAddr, path::Path, process::Command, time::Duration};
use tokio::{sync::oneshot, task::JoinHandle, time::timeout};

#[path = "session_lifecycle/branches.rs"]
mod branches;
#[path = "session_lifecycle/catalog.rs"]
mod catalog;
#[path = "session_lifecycle/diagnostics.rs"]
mod diagnostics;
#[path = "session_lifecycle/export.rs"]
mod export;
#[path = "session_lifecycle/manual_backup.rs"]
mod manual_backup;
#[path = "session_lifecycle/plugin_inventory.rs"]
mod plugin_inventory;

const TOKEN: &str = "lifecycle-test-token";
const NOW: &str = "2026-11-22T00:00:00Z";

struct TestService {
    address: SocketAddr,
    stop: oneshot::Sender<()>,
    task: JoinHandle<std::io::Result<()>>,
}

impl TestService {
    async fn start(data_dir: &Path) -> Self {
        let service = LocalService::open(data_dir, "127.0.0.1:0".parse().unwrap(), TOKEN)
            .await
            .unwrap();
        Self::serve(service)
    }

    fn serve(service: LocalService) -> Self {
        let address = service.local_addr().unwrap();
        let (stop, stopping) = oneshot::channel();
        let task = tokio::spawn(service.serve_until(async {
            let _ = stopping.await;
        }));
        Self {
            address,
            stop,
            task,
        }
    }

    async fn finish(self) {
        self.stop.send(()).unwrap();
        timeout(Duration::from_secs(5), self.task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
}

async fn cli(address: SocketAddr, args: &[&str]) -> Value {
    let args: Vec<_> = args.iter().map(|arg| (*arg).to_owned()).collect();
    let output = tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_codeagent-client"))
            .args(args)
            .env("CODEAGENT_ADDRESS", address.to_string())
            .env("CODEAGENT_BEARER_TOKEN", TOKEN)
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[tokio::test]
async fn cli_status_reports_only_the_current_launchers_available_controls() {
    let data = tempfile::tempdir().unwrap();
    let service = TestService::start(data.path()).await;
    let status = cli(service.address, &["server", "status"]).await;
    assert_eq!(status["status"], "ready");
    assert_eq!(status["can_stop"], true);
    assert_eq!(status["can_create_backup"], true);
    assert!(status.get("can_logout").is_none());
    service.finish().await;
}

#[tokio::test]
async fn archive_and_restore_use_session_versions_and_idempotency_keys_through_real_http() {
    let data = tempfile::tempdir().unwrap();
    let service = TestService::start(data.path()).await;
    let client = Client::connect(service.address, Some(TOKEN)).await.unwrap();
    let session = client
        .create_session(&CreateSession {
            request_id: "session-路径/测试?".into(),
            idempotency_key: "create-key".into(),
            workspace_id: "workspace-local".into(),
            title: "会话版本测试".into(),
            config_profile: "config-default".into(),
        })
        .await
        .unwrap();
    let id = SessionId::from(session.session_id);
    let command = SessionLifecycleCommand {
        request_id: "archive-request".into(),
        idempotency_key: "archive-key".into(),
        state_version: client.get_snapshot(&id).await.unwrap().state_version,
    };
    let receipt = client.archive_session(&id, &command).await.unwrap();
    assert_eq!(receipt.session_id, id.as_str());
    assert_eq!(receipt.state, "Archived");
    assert_eq!(receipt.state_version, command.state_version + 1);
    let repeat = cli(
        service.address,
        &[
            "session",
            "archive",
            id.as_str(),
            "archive-request",
            "archive-key",
            &command.state_version.to_string(),
        ],
    )
    .await;
    assert_eq!(repeat, serde_json::to_value(&receipt).unwrap());
    let restore_args = [
        "session",
        "restore",
        id.as_str(),
        "restore-request",
        "restore-key",
        &receipt.state_version.to_string(),
    ];
    let restored = cli(service.address, &restore_args).await;
    assert_eq!(restored["state"], "Active");
    assert_eq!(restored["state_version"], receipt.state_version + 1);
    let mut stale = command.clone();
    stale.idempotency_key = "stale-key".into();
    assert!(matches!(
        client.archive_session(&id, &stale).await,
        Err(ClientError::Api(problem)) if problem.status == 409 && problem.code == "conflict"
    ));
    let snapshot = client.get_snapshot(&id).await.unwrap();
    assert_eq!(
        (&snapshot.state[..], snapshot.state_version),
        ("Active", receipt.state_version + 1)
    );
    service.finish().await;
}

#[tokio::test]
async fn backup_status_keeps_the_verified_session_cursor_in_maintenance() {
    let data = tempfile::tempdir().unwrap();
    let directory = data.path().join("backups/daily-2026-11-22");
    fs::create_dir_all(&directory).unwrap();
    let store = SqliteStore::open_in_memory().unwrap();
    store
        .create_workspace("w", "local-user", ".", "policy", NOW)
        .unwrap();
    store
        .create_session("rescue", "w", "c", "2027-02-20T00:00:00Z", NOW)
        .unwrap();
    store
        .save_snapshot("snapshot", "rescue", 0, "{}", "digest", "v1", NOW)
        .unwrap();
    let manifest = store
        .create_backup(directory.join("database.sqlite"))
        .unwrap();
    manifest
        .write_json(directory.join("manifest.json"))
        .unwrap();
    fs::create_dir(data.path().join("db")).unwrap();
    fs::write(data.path().join("db/codeagent.sqlite"), "broken").unwrap();

    let service = TestService::start(data.path()).await;
    let client = Client::connect(service.address, Some(TOKEN)).await.unwrap();
    let status = client.service_status().await.unwrap();
    assert_eq!(status.status, "maintenance");
    assert_eq!(
        status.last_successful_full_backup_unix_seconds,
        Some(manifest.completed_at_unix_seconds)
    );
    let id = SessionId::from("rescue");
    let backup = client.session_backup_status(&id).await.unwrap();
    assert_eq!(
        backup.last_successful_full_backup_unix_seconds,
        Some(manifest.completed_at_unix_seconds)
    );
    assert_eq!(
        backup.recoverable_cursor,
        Some(EventCursor::new(id, 0).unwrap())
    );
    assert_eq!(backup.current_cursor, None);
    let report = cli(service.address, &["session", "backup", "rescue"]).await;
    assert_eq!(report["recoverable_cursor"], "rescue:0");
    assert_eq!(report["current_cursor"], Value::Null);
    assert_eq!(
        cli(service.address, &["server", "status"]).await["last_successful_full_backup_unix_seconds"],
        manifest.completed_at_unix_seconds
    );
    service.finish().await;
}
