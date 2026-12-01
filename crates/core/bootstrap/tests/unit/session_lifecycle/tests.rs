//! 生命周期命令必须进入装配选定的代次，不能向下改用默认数据库。

use super::*;
use crate::{router, service::builtin_runtime::BuiltinRuntime};
use axum::{body::Body, http::Request};
use codeagent_plugin_fs::{FileSystemConfig, FileSystemPlugin};
use cordis_rs::Service;
use core_contracts::{
    CancellationToken, SessionLifecycleError, SessionLifecycleStore, SessionTransition,
    fs::FsMutationOwner,
};
use core_services::base::{FileSystemService, SessionLifecycleService};
use std::sync::mpsc;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::{
    task::{Context, Waker},
    time::Duration,
};
use tower::ServiceExt;

struct Writer(Arc<AtomicUsize>);

impl SessionLifecycleStore for Writer {
    fn change(
        &self,
        command: SessionCommand<'_>,
    ) -> Result<SessionTransition, SessionLifecycleError> {
        assert_eq!(command.session_id, "session");
        assert_eq!(command.expected_version, 1);
        assert!(matches!(command.change, SessionChange::Archive));
        self.0.fetch_add(1, Ordering::Relaxed);
        Err(SessionLifecycleError::Busy)
    }
}

#[tokio::test]
async fn archive_uses_selected_store_and_rejects_retired_generation() {
    let hits = Arc::new(AtomicUsize::new(0));
    let mut runtime = BuiltinRuntime::new();
    let writer = runtime
        .mount_service::<_, SessionLifecycleService>(
            SessionLifecyclePlugin,
            Arc::new(Writer(hits.clone())),
        )
        .await
        .unwrap();
    let mut state = ServerState::with_storage(
        codeagent_plugin_session_management::storage::SqliteStore::open_in_memory().unwrap(),
    );
    state.bind_session_lifecycle(writer);
    let app = router(state);
    let archive = || {
        Request::post("/api/v1/sessions/session/archive")
            .header("content-type", "application/json")
            .body(Body::from(
                r#"{"request_id":"request","idempotency_key":"key","state_version":1}"#,
            ))
            .unwrap()
    };
    assert_eq!(
        app.clone().oneshot(archive()).await.unwrap().status(),
        StatusCode::CONFLICT
    );
    runtime
        .unmount(&SessionLifecycleService::NAME.into())
        .await
        .unwrap();
    assert_eq!(
        app.oneshot(archive()).await.unwrap().status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(hits.load(Ordering::Relaxed), 1);
}

struct Committer {
    released: std::sync::Mutex<mpsc::Receiver<()>>,
}

impl SessionLifecycleStore for Committer {
    fn change(&self, _: SessionCommand<'_>) -> Result<SessionTransition, SessionLifecycleError> {
        self.released
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        Ok(SessionTransition {
            state: "Archived",
            state_version: 2,
            committed_at: None,
        })
    }
}

fn archive() -> Request<Body> {
    Request::post("/api/v1/sessions/session/archive")
        .header("content-type", "application/json")
        .body(Body::from(
            r#"{"request_id":"request","idempotency_key":"key","state_version":1}"#,
        ))
        .unwrap()
}

#[tokio::test]
async fn a_dropped_archive_request_still_ends_the_file_session() {
    let mut runtime = BuiltinRuntime::new();
    let workspace = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("note.txt"), "content").unwrap();
    runtime
        .mount_service::<_, FileSystemService>(
            FileSystemPlugin,
            FileSystemConfig::local(workspace.path()),
        )
        .await
        .unwrap();
    let files = runtime.service::<FileSystemService>().unwrap();
    let (release, released) = mpsc::channel();
    let writer = runtime
        .mount_service::<_, SessionLifecycleService>(
            SessionLifecyclePlugin,
            Arc::new(Committer {
                released: std::sync::Mutex::new(released),
            }),
        )
        .await
        .unwrap();
    let mut state = ServerState::with_storage(
        codeagent_plugin_session_management::storage::SqliteStore::open_in_memory().unwrap(),
    );
    state.bind_session_lifecycle(writer);
    state.file_system = Some(FileSystemService::clone(&files));
    let app = router(state);

    let owner = FsMutationOwner {
        session_id: "session".into(),
        subject_id: "local-user".into(),
        workspace_id: None,
    };
    let signal = CancellationToken::new();
    let target = files
        .resolve(std::path::Path::new("note.txt"), None, &signal)
        .await
        .unwrap();
    files.read_text_for(&owner, &target, &signal).await.unwrap();
    assert!(files.probe_read_state(&owner, &target).is_some());

    // The store only commits after the request future has been dropped.
    let mut request = Box::pin(app.clone().oneshot(archive()));
    assert!(
        request
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );
    drop(request);
    release.send(()).unwrap();
    let mut cleared = false;
    for _ in 0..200 {
        if files.probe_read_state(&owner, &target).is_none() {
            cleared = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(cleared, "the committed archive must end the file session");
}
