//! 消息 API 读取已选定的后端，退役后保持无缓存拒绝。

use super::*;
use crate::{router, service::builtin_runtime::BuiltinRuntime};
use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use cordis_rs::Service;
use session_management_contracts::{
    CompletedSessionMessage, SessionMessageQuery, SessionMessageReader,
};
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use tower::ServiceExt;

struct Reader(Arc<AtomicUsize>);

impl SessionMessageReader for Reader {
    fn completed_message(
        &self,
        query: SessionMessageQuery<'_>,
    ) -> io::Result<Option<CompletedSessionMessage>> {
        self.0.fetch_add(1, Ordering::Relaxed);
        assert_eq!(query.session_id, "session");
        assert_eq!(query.message_id, "message");
        assert_eq!(query.owner_id, Some("local-user"));
        Ok(Some(CompletedSessionMessage {
            turn_id: "turn".into(),
            text: "选定的正文".into(),
        }))
    }
}

#[tokio::test]
async fn message_dispatch_respects_credential_and_service_generation() {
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
            &[TokenScope::Read],
            std::time::Duration::from_secs(60),
        )
        .unwrap();
    let bearer = format!("Bearer {}", token.expose_secret());
    let mut state = ServerState::with_storage(storage);
    state.devices = Some(devices);
    let mut runtime = BuiltinRuntime::new();
    let calls = Arc::new(AtomicUsize::default());
    let service = runtime
        .mount_service::<_, SessionMessageService>(
            SessionMessagePlugin,
            Arc::new(Reader(calls.clone())),
        )
        .await
        .unwrap();
    state.bind_session_messages(service);
    let app = router(state);
    let get = |token: &str| {
        Request::get("/api/v1/sessions/session/messages/message")
            .header(header::AUTHORIZATION, token)
            .body(Body::empty())
            .unwrap()
    };
    assert_eq!(
        app.clone()
            .oneshot(get("Bearer wrong"))
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let response = app.clone().oneshot(get(&bearer)).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let body: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 1024).await.unwrap()).unwrap();
    assert_eq!(body["text"], "选定的正文");
    runtime
        .unmount(&SessionMessageService::NAME.into())
        .await
        .unwrap();
    let response = app.oneshot(get(&bearer)).await.unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(calls.load(Ordering::Relaxed), 1);
}
