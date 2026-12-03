use super::*;
use axum::{body::Body, http::Request};
use cordis_rs::sdk::PropertyContextExt as _;
use cordis_rs::{PreparedPlugin, Runtime};
use session_management_contracts::{SessionCreateCommand, SessionCreateError, SessionCreator};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tower::ServiceExt;

#[derive(Default)]
struct SelectedCreator(AtomicUsize);

impl SessionCreator for SelectedCreator {
    fn create_session(&self, command: SessionCreateCommand<'_>) -> Result<(), SessionCreateError> {
        assert_eq!(command.session_id().as_str(), "session-call");
        let request = command.request().expect("完整请求已通过边界校验");
        assert_eq!(request.workspace_id.as_str(), "workspace-local");
        assert_eq!(request.idempotency_key.as_str(), "create-key");
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(SessionCreateError::Busy)
    }
}

fn request(token: Option<&str>, request_id: &str) -> Request<Body> {
    let mut builder = Request::builder()
        .method("POST")
        .uri("/api/v1/sessions")
        .header("content-type", "application/json");
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    builder
        .body(Body::from(
            serde_json::json!({
                "request_id": request_id, "idempotency_key": "create-key",
                "workspace_id": "workspace-local", "title": "title", "config_profile": "default",
            })
            .to_string(),
        ))
        .unwrap()
}

#[tokio::test]
async fn managed_creator_is_called_after_boundary_checks_and_never_falls_back_when_retired() {
    let backend = Arc::new(SelectedCreator::default());
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let fiber = ctx
        .spawn(PreparedPlugin::prepare(SessionCreatePlugin, backend.clone()).unwrap())
        .await
        .unwrap();
    let store =
        codeagent_plugin_session_management::storage::SqliteStore::open_in_memory().unwrap();
    let mut state = ServerState::with_storage(store.clone());
    state.auth_token = Some("test-token".into());
    state.bind_session_creator(
        ctx.reflect()
            .get(cordis_rs::ServiceVisibility::Published)
            .unwrap()
            .unwrap(),
    );
    let app = crate::router(state);
    assert_eq!(
        app.clone()
            .oneshot(request(None, "call"))
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        app.clone()
            .oneshot(request(Some("test-token"), "bad:cursor"))
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(backend.0.load(Ordering::SeqCst), 0);
    assert_eq!(
        app.clone()
            .oneshot(request(Some("test-token"), "call"))
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(backend.0.load(Ordering::SeqCst), 1);
    assert!(!store.session_exists("session-call").unwrap());

    fiber.dispose().await.unwrap();
    assert_eq!(
        app.oneshot(request(Some("test-token"), "call"))
            .await
            .unwrap()
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(backend.0.load(Ordering::SeqCst), 1);
    assert!(!store.session_exists("session-call").unwrap());
}
