//! 对照 SQLite 持久状态验证 Session 的两个公开查询入口。

use super::*;
use crate::device_credentials::TokenScope;
use crate::session_projection::{SessionProjectionPlugin, SessionProjectionService};
use cordis_rs::sdk::PropertyContextExt as _;
use cordis_rs::{PreparedPlugin, Runtime};
use core_contracts::SessionRecovery;
use session_management_contracts::{
    SessionBranchCatalog, SessionBranchEntry, SessionProjection, SessionProjectionError,
    SessionProjectionReader, SessionProjectionSnapshot,
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

#[derive(Default)]
struct SelectedProjection(AtomicUsize);

impl SessionProjectionReader for SelectedProjection {
    fn session_visible(&self, _: &str, _: Option<&str>) -> Result<bool, SessionProjectionError> {
        unreachable!("投影测试只使用原子读取入口")
    }

    fn turn_owned(&self, _: &str, _: &str) -> Result<bool, SessionProjectionError> {
        unreachable!("投影测试只使用原子读取入口")
    }

    fn read_session_projection(
        &self,
        session_id: &str,
        owner: Option<&str>,
        schema_version: &str,
    ) -> Result<Option<SessionProjection>, SessionProjectionError> {
        assert_eq!(owner, Some("local-user"));
        assert_eq!(schema_version, crate::SNAPSHOT_SCHEMA_VERSION);
        self.0.fetch_add(1, Ordering::Relaxed);
        Ok(Some(SessionProjection {
            session_id: if session_id == "foreign-session" {
                "another-session".into()
            } else {
                session_id.into()
            },
            owner_id: if session_id == "foreign-owner" {
                "another-user".into()
            } else {
                "local-user".into()
            },
            state: if session_id == "isolated" {
                "RecoveryError".into()
            } else {
                "Archived".into()
            },
            state_version: 42,
            retention_until: "2031-02-03T02:04:05+01:00".into(),
            snapshot: matches!(session_id, "isolated" | "foreign-snapshot").then(|| {
                SessionProjectionSnapshot {
                    snapshot_id: "private-snapshot".into(),
                    session_id: if session_id == "foreign-snapshot" {
                        "another-session".into()
                    } else {
                        session_id.into()
                    },
                    last_sequence: 5,
                    snapshot_json: "{}".into(),
                    schema_version: schema_version.into(),
                }
            }),
            branch_catalog: (session_id == "isolated").then(|| SessionBranchCatalog {
                last_sequence: 5,
                branches: vec![SessionBranchEntry {
                    branch_id: "private-branch".into(),
                    parent_branch_id: None,
                    latest_fork_event_id: "private-event".into(),
                }],
            }),
            recovery: (session_id == "foreign-recovery").then(|| SessionRecovery {
                session_id: "another-session".into(),
                state: "RecoveryError".into(),
                revision: 1,
                issue_code: "foreign-evidence".into(),
                sequence: Some(5),
            }),
        }))
    }
}

#[tokio::test]
async fn native_projection_enforces_identity_and_does_not_fall_back_after_disposal() {
    let store = SqliteStore::open_in_memory().unwrap();
    persist_session(&store, "s").unwrap();
    let devices =
        codeagent_plugin_identity_and_credentials::create_credentials(store.clone()).unwrap();
    devices
        .register_device("reader", "local-user", "keychain://reader")
        .unwrap();
    let token = devices
        .issue_token("reader", &[TokenScope::Read], Duration::from_secs(60))
        .unwrap();
    let mut state = ServerState::with_storage(store);
    state.devices = Some(devices);

    let selected = Arc::new(SelectedProjection::default());
    let rt = Runtime::new(tokio::runtime::Handle::current());
    let context = rt.context();
    let fiber = context
        .spawn(PreparedPlugin::prepare(SessionProjectionPlugin, selected.clone()).unwrap())
        .await
        .unwrap();
    state.bind_session_projection(
        context
            .reflect()
            .get::<SessionProjectionService>(cordis_rs::ServiceVisibility::Published)
            .unwrap()
            .unwrap(),
    );
    let app = router(state);
    let request = |path: &str| {
        Request::builder()
            .uri(path)
            .header("authorization", format!("Bearer {}", token.expose_secret()))
            .body(Body::empty())
            .unwrap()
    };

    for path in ["/api/v1/sessions/s", "/api/v1/sessions/s/snapshot"] {
        let response = app.clone().oneshot(request(path)).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert_eq!(response.headers()["cache-control"], "no-store");
        let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
        let snapshot: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(snapshot["state_version"], 42);
    }

    for foreign in ["foreign-session", "foreign-owner"] {
        let path = format!("/api/v1/sessions/{foreign}/snapshot");
        let response = app.clone().oneshot(request(&path)).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
    }
    for foreign in ["foreign-snapshot", "foreign-recovery"] {
        let path = format!("/api/v1/sessions/{foreign}/snapshot");
        let response = app.clone().oneshot(request(&path)).await.unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE, "{path}");
    }
    let response = app
        .clone()
        .oneshot(request("/api/v1/sessions/isolated/snapshot"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let isolated: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(isolated["state"], "RecoveryError");
    assert!(isolated["snapshot_id"].is_null());
    assert!(isolated.get("branch_catalog").is_none());
    assert_eq!(isolated["last_sequence"], 0);

    fiber.dispose().await.unwrap();
    let retired = app
        .oneshot(request("/api/v1/sessions/s/snapshot"))
        .await
        .unwrap();
    assert_eq!(retired.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(selected.0.load(Ordering::Relaxed), 7);
}

#[tokio::test]
async fn both_session_reads_require_a_configured_bearer() {
    let state = ServerState::with_auth_token("test-token");
    state.app.lock().unwrap().create_session("s".into());
    let app = router(state);
    for path in ["/api/v1/sessions/s", "/api/v1/sessions/s/snapshot"] {
        let response = app
            .clone()
            .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
    }
}

#[tokio::test]
async fn both_session_reads_report_persisted_state_without_an_app_projection() {
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("sessions.sqlite");
    let store = SqliteStore::open(&database).unwrap();
    persist_session(&store, "s").unwrap();
    rusqlite::Connection::open(database)
        .unwrap()
        .execute(
            "UPDATE sessions SET state = 'Archived', state_version = 4 WHERE session_id = 's'",
            [],
        )
        .unwrap();
    let app = router(ServerState::with_storage(store));
    for path in ["/api/v1/sessions/s", "/api/v1/sessions/s/snapshot"] {
        let response = app
            .clone()
            .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
        let snapshot: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(snapshot["state"], "Archived");
        assert_eq!(snapshot["state_version"], 4);
        assert_eq!(snapshot["last_sequence"], 0);
    }
}

#[tokio::test]
async fn embedded_session_reads_hide_another_owners_session() {
    let store = SqliteStore::open_in_memory().unwrap();
    let timestamp = "2026-11-22T00:00:00Z";
    store
        .create_workspace("private", "other-user", ".", "default", timestamp)
        .unwrap();
    store
        .create_session("s", "private", "default", timestamp, timestamp)
        .unwrap();
    let devices =
        codeagent_plugin_identity_and_credentials::create_credentials(store.clone()).unwrap();
    devices
        .register_device("reader", "local-user", "keychain://reader")
        .unwrap();
    let token = devices
        .issue_token("reader", &[TokenScope::Read], Duration::from_secs(60))
        .unwrap();
    let mut state = ServerState::with_storage(store);
    state.devices = Some(devices);
    let app = router(state);
    for path in ["/api/v1/sessions/s", "/api/v1/sessions/s/snapshot"] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(path)
                    .header("authorization", format!("Bearer {}", token.expose_secret()))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
    }
}
