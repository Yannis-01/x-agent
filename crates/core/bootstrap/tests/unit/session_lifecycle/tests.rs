//! 生命周期命令必须进入装配选定的代次，不能向下改用默认数据库。

use super::*;
use crate::{router, service::builtin_runtime::BuiltinRuntime};
use axum::{body::Body, http::Request};
use codeagent_plugin_core_primitives::FsObservationPolicyPlugin;
use codeagent_plugin_tool_execution::FileSystemClient;
use cordis_rs::Service;
use core_contracts::{
    PluginId, SessionLifecycleError, SessionLifecycleStore, SessionTransition,
    fs::{
        FsError, FsErrorCode, FsMutationOwner, FsObservation, FsTarget, FsTargetKey, FsVersion,
        FsWriteIntent,
    },
};
use core_services::base::{FsIntentArgs, FsObservedArgs, FsObservedEvent, FsWriteIntentEvent};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::{path::PathBuf, sync::mpsc};
use std::{
    task::{Context, Waker},
    time::{Duration, Instant},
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
async fn a_dropped_archive_request_still_clears_file_observations() {
    let mut runtime = BuiltinRuntime::new();
    runtime
        .mount(
            PluginId::from(FsObservationPolicyPlugin::NAME),
            FsObservationPolicyPlugin,
            Default::default(),
        )
        .await
        .unwrap();
    let context = runtime.context();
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
    state.file_system = Some(FileSystemClient::new(context.clone(), true));
    let app = router(state);

    let path = PathBuf::from("/tmp/note.txt");
    let target = FsTarget::new(FsTargetKey::new(&path), path);
    let owner = FsMutationOwner {
        session_id: "session".into(),
        subject_id: "local-user".into(),
        workspace_id: None,
    };
    let decision = || async {
        context
            .waterfall::<FsWriteIntentEvent, _, _>(
                FsIntentArgs {
                    target: target.clone(),
                    owner: Some(owner.clone()),
                },
                |_| {
                    std::future::ready(Ok(Err(FsError::new(FsErrorCode::Unavailable, "no policy"))))
                },
            )
            .await
            .unwrap()
    };
    context
        .emit::<FsObservedEvent>(FsObservedArgs {
            target: target.clone(),
            owner: Some(owner.clone()),
            observation: Some(FsObservation::Present {
                version: FsVersion::new("v1"),
            }),
            started_at: Instant::now(),
            completed_at: Instant::now(),
        })
        .unwrap();
    assert_eq!(
        decision().await.unwrap(),
        FsWriteIntent::ReplaceIfVersion {
            version: FsVersion::new("v1")
        }
    );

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
        if matches!(decision().await, Ok(FsWriteIntent::CreateIfAbsent)) {
            cleared = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(cleared, "the committed archive must clear observations");
}
