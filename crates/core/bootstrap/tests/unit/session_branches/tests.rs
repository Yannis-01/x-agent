//! 分支 API 的选定后端、参数校验与退役边界。

use super::*;
use crate::{router, service::builtin_runtime::BuiltinRuntime};
use axum::{body::Body, http::Request};
use context_management_contracts::{BranchCreateError, SessionBranchCommand, SessionBranchWriter};
use cordis_rs::Service;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tower::ServiceExt;

struct Writer(Arc<AtomicUsize>);

impl SessionBranchWriter for Writer {
    fn create_checked_branch(
        &self,
        command: SessionBranchCommand<'_>,
    ) -> Result<(), BranchCreateError> {
        self.0.fetch_add(1, Ordering::Relaxed);
        assert_eq!(command.session_id, "session");
        assert_eq!(command.branch_id, "fork");
        assert_eq!(command.parent_branch_id, Some("parent"));
        assert_eq!(command.fork_event_id, Some("cut"));
        assert_eq!(command.owner_id, Some("local-user"));
        Err(BranchCreateError::Busy)
    }
}

#[tokio::test]
async fn branch_dispatch_uses_selected_command_backend_and_fails_closed_after_retirement() {
    let storage =
        codeagent_plugin_session_management::storage::SqliteStore::open_in_memory().unwrap();
    let devices =
        codeagent_plugin_identity_and_credentials::create_credentials(storage.clone()).unwrap();
    devices
        .register_device("test", "local-user", "keychain:test")
        .unwrap();
    let token = devices
        .issue_token(
            "test",
            &[TokenScope::Write],
            std::time::Duration::from_secs(60),
        )
        .unwrap();
    let bearer = format!("Bearer {}", token.expose_secret());
    let mut state = ServerState::with_storage(storage);
    state.devices = Some(devices);
    let mut runtime = BuiltinRuntime::new();
    let calls = Arc::new(AtomicUsize::default());
    let branch = runtime
        .mount_service::<_, SessionBranchService>(
            SessionBranchPlugin,
            Arc::new(Writer(calls.clone())),
        )
        .await
        .unwrap();
    state.bind_session_branch(branch);
    let app = router(state);
    let post = |token: &str, branch: &str| {
        Request::post("/api/v1/sessions/session/branches")
            .header("authorization", token)
            .header("content-type", "application/json")
            .body(Body::from(serde_json::json!({"branch_id":branch,"parent_branch_id":"parent","fork_event_id":"cut"}).to_string()))
            .unwrap()
    };
    for (token, branch, status) in [
        ("Bearer wrong", "fork", StatusCode::UNAUTHORIZED),
        (bearer.as_str(), "bad:fork", StatusCode::BAD_REQUEST),
        (bearer.as_str(), "fork", StatusCode::CONFLICT),
    ] {
        assert_eq!(
            app.clone()
                .oneshot(post(token, branch))
                .await
                .unwrap()
                .status(),
            status
        );
    }
    runtime
        .unmount(&SessionBranchService::NAME.into())
        .await
        .unwrap();
    assert_eq!(
        app.oneshot(post(&bearer, "fork")).await.unwrap().status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(calls.load(Ordering::Relaxed), 1);
}
