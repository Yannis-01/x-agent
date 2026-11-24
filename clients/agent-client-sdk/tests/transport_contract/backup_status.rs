//! 备份时间范围只接受与会话游标对应的可表示时间。

use super::*;
use agent_client_sdk::PossibleEventLossWindow;
use axum::http::{HeaderMap, header};
use serde_json::Value;
use std::{
    collections::VecDeque,
    process::{Command, Stdio},
    sync::{Arc, Mutex},
};

#[tokio::test]
async fn backup_status_preserves_verified_loss_bounds_and_legacy_unknown() {
    use axum::extract::Path;

    let route = get(|Path(id): Path<String>| async move {
        let recovered = format!("{id}:9223372036854775806");
        let newer = format!("{id}:9223372036854775807");
        let earliest = 1_795_305_600_000_u64;
        let latest = earliest + 2;
        let mut body = json!({
            "last_successful_full_backup_unix_seconds": 1795305599,
            "recoverable_cursor": &recovered,
            "current_cursor": &newer,
        });
        let window = match id.as_str() {
            "legacy" => return Json(body),
            "maintenance" => {
                body["current_cursor"] = serde_json::Value::Null;
                serde_json::Value::Null
            }
            "no-gap" => {
                body["current_cursor"] = json!(recovered);
                json!({"earliest_unix_millis": earliest, "latest_unix_millis": latest})
            }
            "missing-cursor" => {
                body["recoverable_cursor"] = serde_json::Value::Null;
                json!({"earliest_unix_millis": earliest, "latest_unix_millis": latest})
            }
            "inverted" => json!({"earliest_unix_millis": latest, "latest_unix_millis": earliest}),
            "out-of-range" => {
                json!({"earliest_unix_millis": earliest, "latest_unix_millis": 8_640_000_000_000_001_u64})
            }
            _ => json!({"earliest_unix_millis": earliest, "latest_unix_millis": latest}),
        };
        body["possible_event_loss_window"] = window;
        Json(body)
    });
    let (address, task) = listen(Router::new().route("/api/v1/sessions/{id}/backup", route)).await;
    let client = Client::connect(address, None).await.unwrap();
    let known = client
        .session_backup_status(&SessionId::from("known"))
        .await
        .unwrap();
    assert_eq!(known.current_cursor.unwrap().sequence(), i64::MAX);
    assert_eq!(
        known.possible_event_loss_window,
        Some(PossibleEventLossWindow {
            earliest_unix_millis: 1_795_305_600_000,
            latest_unix_millis: 1_795_305_600_002,
        })
    );
    for id in ["legacy", "maintenance"] {
        assert!(
            client
                .session_backup_status(&SessionId::from(id))
                .await
                .unwrap()
                .possible_event_loss_window
                .is_none()
        );
    }
    for id in ["no-gap", "missing-cursor", "inverted", "out-of-range"] {
        assert!(matches!(
            client.session_backup_status(&SessionId::from(id)).await,
            Err(ClientError::Protocol(_))
        ));
    }

    let known = cli_json(address, &["session", "backup", "known"]).await;
    assert_eq!(
        known["last_successful_full_backup_unix_seconds"],
        1795305599
    );
    assert_eq!(known["recoverable_cursor"], "known:9223372036854775806");
    assert_eq!(known["current_cursor"], "known:9223372036854775807");
    assert_eq!(
        known["possible_event_loss_window"],
        json!({
            "earliest_unix_millis": 1_795_305_600_000_u64,
            "latest_unix_millis": 1_795_305_600_002_u64,
        })
    );
    let maintenance = cli_json(address, &["session", "backup", "maintenance"]).await;
    assert_eq!(
        maintenance["recoverable_cursor"],
        "maintenance:9223372036854775806"
    );
    assert_eq!(maintenance.get("current_cursor"), Some(&Value::Null));
    assert_eq!(
        maintenance.get("possible_event_loss_window"),
        Some(&Value::Null)
    );
    let legacy = cli_json(address, &["session", "backup", "legacy"]).await;
    assert_eq!(legacy.get("possible_event_loss_window"), Some(&Value::Null));
    task.abort();
}

#[tokio::test]
async fn cli_server_status_preserves_observed_recovery_and_retention_without_imputing_a_loss_bound()
{
    let timing = json!({
        "duration_millis": 0, "completed_at_unix_seconds": 1795305600,
        "reached": "read_only_maintenance",
    });
    let legacy = json!({
        "status": "Ready", "active_sessions": 0,
        "last_successful_full_backup_unix_seconds": null,
    });
    let mut maintenance = legacy.clone();
    maintenance["status"] = json!("Maintenance");
    maintenance["last_successful_full_backup_unix_seconds"] = json!(1795305599);
    maintenance["last_backup_recovery"] = timing.clone();
    let mut ready = maintenance.clone();
    ready["status"] = json!("Ready");
    ready["backup_retention_days"] = json!(18);

    let responses = Arc::new(Mutex::new(VecDeque::from([legacy, maintenance, ready])));
    let route = get(move |headers: HeaderMap| {
        assert_eq!(headers[header::AUTHORIZATION], "Bearer test-backup-reader");
        let reply = responses.lock().unwrap().pop_front().unwrap();
        async move { Json(reply) }
    });
    let (address, task) = listen(Router::new().route("/api/v1/status", route)).await;

    let legacy = cli_json(address, &["server", "status"]).await;
    assert_eq!(
        legacy.get("last_successful_full_backup_unix_seconds"),
        Some(&Value::Null)
    );
    assert!(legacy.get("last_backup_recovery").is_none());
    assert!(legacy.get("backup_retention_days").is_none());
    let maintenance = cli_json(address, &["server", "status"]).await;
    assert_eq!(maintenance["status"], "Maintenance");
    assert_eq!(maintenance["last_backup_recovery"], timing);
    assert!(maintenance.get("backup_retention_days").is_none());
    assert!(maintenance.get("possible_event_loss_window").is_none());
    let ready = cli_json(address, &["server", "status"]).await;
    assert_eq!(ready["status"], "Ready");
    assert_eq!(ready["last_backup_recovery"], timing);
    assert_eq!(ready["backup_retention_days"], 18);
    assert_eq!(
        ready["last_successful_full_backup_unix_seconds"],
        1795305599
    );
    assert!(ready.get("possible_event_loss_window").is_none());
    task.abort();
}

async fn cli_json(address: SocketAddr, args: &[&'static str]) -> Value {
    let args = args.to_vec();
    let output = tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_codeagent-client"))
            .args(args)
            .env("CODEAGENT_ADDRESS", address.to_string())
            .env("CODEAGENT_BEARER_TOKEN", "test-backup-reader")
            .stdin(Stdio::null())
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
