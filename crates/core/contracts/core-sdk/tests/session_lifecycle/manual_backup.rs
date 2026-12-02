//! 真实回环服务上的手动备份确认。

use super::{TOKEN, TestService};
use core_sdk::{BackupCommand, BackupConfirmation, BackupReport, Client, ClientError};
use serde_json::Value;
use std::{
    fs,
    io::Write,
    net::SocketAddr,
    path::Path,
    process::{Command, Output, Stdio},
    time::Duration,
};
use tokio::time::{sleep, timeout};

#[tokio::test]
async fn sdk_confirmation_publishes_once_and_preserves_the_receipt_on_retry() {
    let data = tempfile::tempdir().unwrap();
    let service = TestService::start(data.path()).await;
    let client = Client::connect(service.address, Some(TOKEN)).await.unwrap();
    wait_for_daily_backup(&client).await;

    let command = BackupCommand {
        request_id: "manual-sdk-request".into(),
        idempotency_key: "manual-sdk-key".into(),
    };
    let confirmation = client.prepare_backup(&command).await.unwrap();
    assert!((1..=60).contains(&confirmation.expires_in_seconds()));
    assert_eq!(manual_backups(data.path()), 0);
    assert!(!format!("{confirmation:?}").contains("token:"));

    let report = confirm_backup(&client, &confirmation).await;
    assert_eq!(report.state, "completed");
    assert!(report.file_size_bytes > 0);
    assert_eq!(report.sha256.len(), 64);
    assert_eq!(manual_backups(data.path()), 1);
    assert!(
        data.path()
            .join("backups")
            .join(&report.backup_id)
            .join("database.sqlite")
            .is_file()
    );
    assert_eq!(confirm_backup(&client, &confirmation).await, report);
    assert_eq!(manual_backups(data.path()), 1);
    service.finish().await;
}

async fn confirm_backup(client: &Client, confirmation: &BackupConfirmation) -> BackupReport {
    timeout(Duration::from_secs(5), async {
        loop {
            match client.confirm_backup(confirmation).await {
                Ok(report) => return report,
                Err(ClientError::Api(problem)) if problem.retryable => {
                    let delay = problem
                        .retry_after
                        .map(Duration::from_secs)
                        .unwrap_or(Duration::from_millis(100));
                    sleep(delay).await;
                }
                Err(error) => panic!("backup failed: {error}"),
            }
        }
    })
    .await
    .expect("backup confirmation timed out")
}

#[tokio::test]
async fn cli_requires_explicit_stdin_confirmation_and_only_prints_the_completed_receipt() {
    let data = tempfile::tempdir().unwrap();
    let service = TestService::start(data.path()).await;
    let client = Client::connect(service.address, Some(TOKEN)).await.unwrap();
    wait_for_daily_backup(&client).await;

    let declined = cli_manual_backup(service.address, b"no\n").await;
    assert!(!declined.status.success());
    assert!(declined.stdout.is_empty());
    assert_eq!(manual_backups(data.path()), 0);
    let accepted = cli_manual_backup(service.address, b"yes\n").await;
    assert!(
        accepted.status.success(),
        "{}",
        String::from_utf8_lossy(&accepted.stderr)
    );
    let body: Value = serde_json::from_slice(&accepted.stdout).unwrap();
    assert_eq!(body["state"], "completed");
    assert!(body.get("confirmation_token").is_none());
    assert_eq!(manual_backups(data.path()), 1);
    service.finish().await;
}

async fn wait_for_daily_backup(client: &Client) {
    timeout(Duration::from_secs(5), async {
        while client
            .service_status()
            .await
            .unwrap()
            .last_successful_full_backup_unix_seconds
            .is_none()
        {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

fn manual_backups(data: &Path) -> usize {
    fs::read_dir(data.join("backups"))
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("manual-"))
        .count()
}

async fn cli_manual_backup(address: SocketAddr, input: &'static [u8]) -> Output {
    tokio::task::spawn_blocking(move || {
        let mut child = Command::new(env!("CARGO_BIN_EXE_codeagent-client"))
            .args(["backup", "create", "manual-cli-request", "manual-cli-key"])
            .env("CODEAGENT_ADDRESS", address.to_string())
            .env("CODEAGENT_BEARER_TOKEN", TOKEN)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(input).unwrap();
        if input == b"yes\n" {
            // 首次 WAL 采集可能与手动备份争锁，允许 CLI 用同一确认令牌重试。
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while std::time::Instant::now() < deadline && child.try_wait().unwrap().is_none() {
                std::thread::sleep(Duration::from_millis(20));
                if stdin.write_all(input).is_err() {
                    break;
                }
            }
        }
        drop(stdin);
        child.wait_with_output().unwrap()
    })
    .await
    .unwrap()
}
