//! 验证首次恢复成功后，运行时准备期间出现的队列错误只开放诊断维护。

use super::{LocalService, TOKEN, builtin_persistence, get, loopback, request};
use codeagent_plugin_session_management::storage::{SqliteStore, StorageError};
use core_bootstrap::{BuiltinPersistencePhase, ReasonCode, StatusFile};
use std::{io, path::Path, time::Duration};
use tokio::{sync::oneshot, time::timeout};

#[tokio::test]
async fn late_recovery_keeps_sqlite_and_diagnostics_active_and_rejects_business_writes() {
    let directory = tempfile::tempdir().unwrap();
    let service = open_injecting_orphan(directory.path()).await.unwrap();
    assert!(service.device_credentials().is_none());
    let address = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));

    let authorization = format!("Authorization: Bearer {TOKEN}\r\n");
    // Reading global settings can migrate files, so it must retire with the settings plugin.
    let settings = get(address, "/api/v1/global/config", &authorization).await;
    assert!(settings.starts_with("HTTP/1.1 503"), "{settings}");
    let status = get(address, "/api/v1/status", &authorization).await;
    assert!(status.starts_with("HTTP/1.1 200"), "{status}");
    let status: serde_json::Value =
        serde_json::from_str(status.split_once("\r\n\r\n").unwrap().1).unwrap();
    let aggregate = get(address, "/api/v1/recovery", &authorization).await;
    assert!(aggregate.starts_with("HTTP/1.1 200"), "{aggregate}");
    let aggregate: serde_json::Value =
        serde_json::from_str(aggregate.split_once("\r\n\r\n").unwrap().1).unwrap();
    let evidence = get(address, "/api/v1/recovery/report", &authorization).await;
    assert!(evidence.starts_with("HTTP/1.1 200"), "{evidence}");
    assert!(evidence.contains("cache-control: no-store"));
    assert!(!evidence.contains("no-turn"));
    let evidence: serde_json::Value =
        serde_json::from_str(evidence.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(aggregate["state"], "RecoveryError");
    for key in ["state", "sessions_checked", "issues", "recoverable_turns"] {
        assert_eq!(aggregate[key], evidence[key], "{key}");
    }
    assert!(aggregate.get("sessions").is_none());
    let snapshot = get(
        address,
        "/api/v1/sessions/late-orphan/snapshot",
        &authorization,
    )
    .await;
    assert!(snapshot.starts_with("HTTP/1.1 200"), "{snapshot}");
    let snapshot: serde_json::Value =
        serde_json::from_str(snapshot.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(snapshot["session_id"], "late-orphan");
    let export = get(
        address,
        "/api/v1/sessions/late-orphan/exports/unpublished",
        &authorization,
    )
    .await;
    assert!(export.starts_with("HTTP/1.1 404"), "{export}");
    let rejected_export = request(
        address,
        "POST",
        "/api/v1/sessions/late-orphan/export",
        &format!("{authorization}Content-Type: application/json\r\n"),
        r#"{"request_id":"request","idempotency_key":"export","state_version":0}"#,
    )
    .await;
    assert!(
        rejected_export.starts_with("HTTP/1.1 503"),
        "{rejected_export}"
    );
    let response = request(
        address,
        "POST",
        "/api/v1/sessions",
        &format!("{authorization}Content-Type: application/json\r\n"),
        r#"{"session_id":"blocked-after-late-recovery"}"#,
    )
    .await;
    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), running)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    assert_eq!(status["status"], "maintenance");
    assert!(response.starts_with("HTTP/1.1 503"), "{response}");
    assert_eq!(
        status["observations"]["cordis"],
        serde_json::json!({
            "active_fibers": 12,
            "pending_fibers": 0,
            "transitioning_fibers": 0,
            "unavailable_fibers": 0
        })
    );
}

#[tokio::test]
async fn late_recovery_rejects_pending_reattachment() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path();
    builtin_persistence::prepare_pending_reattachment(data).await;
    assert!(open_injecting_orphan(data).await.is_err());
    assert_eq!(
        StatusFile::new(data).read().unwrap().unwrap().reason_code,
        ReasonCode::BuiltinPersistenceUnavailable
    );
    builtin_persistence::assert_phase(data, 2, BuiltinPersistencePhase::ReattachPending);
}

async fn open_injecting_orphan(data: &Path) -> io::Result<LocalService> {
    let database = data.join("db/codeagent.sqlite");
    LocalService::open_with_runtime(
        data,
        loopback(),
        TOKEN,
        &codeagent_plugin_configuration_and_feature_flags::Profile::default(),
        codeagent_plugin_extension_management::TrustedKeyRing::default(),
        async move |service: &mut LocalService| {
            // 该回调仅在首次校验成功的可写阶段执行。孤立队列项会阻止二次恢复校验。
            assert!(service.device_credentials().is_some());
            let store = SqliteStore::open(&database).unwrap();
            let now = "2026-11-22T00:00:00Z";
            store
                .create_workspace(
                    "recovery-workspace",
                    "local-user",
                    "./late-recovery",
                    "local",
                    now,
                )
                .unwrap();
            store
                .create_session(
                    "late-orphan",
                    "recovery-workspace",
                    "cfg",
                    "2027-02-20T00:00:00Z",
                    now,
                )
                .unwrap();
            store
                .admit_queue_entry("late-orphan", "queue", "request", "key", "no-turn", now)
                .unwrap();
            assert!(matches!(
                store.validate_turn_queue(),
                Err(StorageError::Recovery(_))
            ));
            Ok(())
        },
        |_| Ok(()),
    )
    .await
}
