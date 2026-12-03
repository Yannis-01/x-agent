//! 生命周期命令必须进入装配选定的代次，不能向下改用默认数据库。

use super::*;
use crate::{router, service::builtin_runtime::BuiltinRuntime};
use axum::{body::Body, http::Request};
use cordis_rs::Service;
use core_contracts::{SessionLifecycleError, SessionLifecycleStore, SessionTransition};
use session_management_contracts::services::SessionLifecycleService;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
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
