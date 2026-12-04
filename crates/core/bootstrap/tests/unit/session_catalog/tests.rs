use super::*;
use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use context_management_contracts::{SessionCatalogError, SessionCatalogReader};
use cordis_rs::{PreparedPlugin, Runtime};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tower::ServiceExt;

#[derive(Default)]
struct SelectedCatalog(AtomicUsize);

impl SessionCatalogReader for SelectedCatalog {
    fn read_session_catalog(
        &self,
        owner: &str,
        after: Option<&str>,
        limit: u32,
    ) -> Result<Vec<SessionCatalogEntry>, SessionCatalogError> {
        assert_eq!(owner, "local-user");
        assert_eq!(after, Some("cursor"));
        assert_eq!(limit, 2);
        self.0.fetch_add(1, Ordering::Relaxed);
        Ok(["fixture-first", "fixture-second"]
            .into_iter()
            .map(|session_id| SessionCatalogEntry {
                session_id: session_id.into(),
                workspace_id: "fixture".into(),
                title: Some("selected".into()),
                state: "Active".into(),
                state_version: 1,
                updated_at: "2026-11-23T00:00:00Z".into(),
                retention_until: Some("2031-02-03T02:04:05+01:00".into()),
            })
            .collect())
    }
}

fn request(token: Option<&str>, query: &str) -> Request<Body> {
    let mut builder = Request::builder().uri(format!("/api/v1/sessions?{query}"));
    if let Some(token) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    builder.body(Body::empty()).unwrap()
}

#[tokio::test]
async fn authenticated_catalog_uses_selected_reader_and_retired_reader_cannot_fall_back() {
    let sqlite =
        codeagent_plugin_session_management::storage::SqliteStore::open_in_memory().unwrap();
    sqlite
        .create_legacy_local_session("sqlite-fallback")
        .unwrap();
    let mut state = ServerState::with_storage(sqlite);
    state.auth_token = Some("local-token".into());
    let selected = Arc::new(SelectedCatalog::default());
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let fiber = context
        .spawn(PreparedPlugin::prepare(SessionCatalogPlugin, selected.clone()).unwrap())
        .await
        .unwrap();
    state.bind_session_catalog(
        context
            .get::<crate::session_catalog::SessionCatalogService>()
            .unwrap()
            .trace(context.clone())
            .original()
            .clone(),
    );
    let app = crate::router(state);

    let denied = app
        .clone()
        .oneshot(request(None, "limit=1&after=cursor"))
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
    let malformed = app
        .clone()
        .oneshot(request(Some("local-token"), "limit=0"))
        .await
        .unwrap();
    assert_eq!(malformed.status(), StatusCode::BAD_REQUEST);
    assert_eq!(selected.0.load(Ordering::Relaxed), 0);

    let response = app
        .clone()
        .oneshot(request(Some("local-token"), "limit=1&after=cursor"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    let page: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(page["next_after"], "fixture-first");
    assert_eq!(page["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(page["sessions"][0]["session_id"], "fixture-first");
    assert_eq!(
        page["sessions"][0]["retention_until"],
        "2031-02-03T01:04:05Z"
    );

    fiber.dispose().await.unwrap();
    let retired = app
        .oneshot(request(Some("local-token"), "limit=1&after=cursor"))
        .await
        .unwrap();
    assert_eq!(retired.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(selected.0.load(Ordering::Relaxed), 1);
}
