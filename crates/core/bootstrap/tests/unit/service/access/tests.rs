use super::*;
use axum::http::HeaderMap;
use codeagent_plugin_configuration_and_feature_flags::RateLimit;

fn credentials(token: &'static str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(header::AUTHORIZATION, token.parse().unwrap());
    headers
}

#[tokio::test]
async fn provider_catalog_scope_is_applied_before_dispatch_and_does_not_grant_generic_read() {
    use axum::{
        body::{Body, to_bytes},
        middleware,
    };
    use std::time::Duration;
    use tower::ServiceExt;

    let store =
        codeagent_plugin_session_management::storage::SqliteStore::open_in_memory().unwrap();
    let devices =
        codeagent_plugin_identity_and_credentials::create_credentials(store.clone()).unwrap();
    devices
        .register_device("fixture", "local-user", "keychain:fixture")
        .unwrap();
    let ttl = Duration::from_secs(60);
    let scoped = devices
        .issue_token("fixture", &[TokenScope::ProvidersRead], ttl)
        .unwrap();
    let read = devices
        .issue_token("fixture", &[TokenScope::Read], ttl)
        .unwrap();
    let mut state = ServerState::with_storage(store);
    state.devices = Some(devices);
    let (_stop, shutdown) = watch::channel(false);
    let access = LocalAccess::new(
        "127.0.0.1:8765".parse().unwrap(),
        state.clone(),
        TokenBucket::new(&RateLimit::default()).unwrap(),
        false,
        Arc::new(tempfile::tempfile().unwrap()),
        shutdown,
    );
    let app = crate::router(state).layer(middleware::from_fn(move |request, next| {
        check(access.clone(), request, next)
    }));
    for (path, secret, expected, code) in [
        (
            crate::model_http::CATALOG_PATH,
            "wrong",
            StatusCode::UNAUTHORIZED,
            "permission_denied",
        ),
        (
            crate::model_http::CATALOG_PATH,
            read.expose_secret(),
            StatusCode::FORBIDDEN,
            "auth.scope_insufficient",
        ),
        (
            crate::model_http::CATALOG_PATH,
            scoped.expose_secret(),
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
        ),
        (
            "/api/v1/status",
            scoped.expose_secret(),
            StatusCode::UNAUTHORIZED,
            "permission_denied",
        ),
    ] {
        let request = axum::http::Request::get(path)
            .header(header::HOST, "127.0.0.1:8765")
            .header(header::AUTHORIZATION, format!("Bearer {secret}"))
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), expected);
        let body = to_bytes(response.into_body(), 4096).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["code"], code);
    }
}

#[test]
fn upgraded_connection_rechecks_access_and_uses_the_shared_write_bucket() {
    let (stop, signal) = watch::channel(false);
    let access = LocalAccess::new(
        "127.0.0.1:8765".parse().unwrap(),
        ServerState::with_auth_token("secret"),
        TokenBucket::new(&RateLimit {
            token_bucket_capacity: 1,
            token_bucket_refill_per_second: 1,
        })
        .unwrap(),
        false,
        Arc::new(tempfile::tempfile().unwrap()),
        signal,
    );
    let valid = credentials("Bearer secret");
    assert_eq!(
        access
            .authorize_ws_write(&credentials("Bearer wrong"), "s")
            .err()
            .unwrap()
            .0,
        StatusCode::UNAUTHORIZED
    );
    assert!(access.authorize_ws_write(&valid, "s").is_ok());
    let (status, issue) = access
        .clone()
        .authorize_ws_write(&valid, "s")
        .err()
        .unwrap();
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(issue.retry_after, Some(1));
    stop.send(true).unwrap();
    assert_eq!(
        access.authorize_ws_write(&valid, "s").err().unwrap().0,
        StatusCode::SERVICE_UNAVAILABLE
    );
}

#[tokio::test]
async fn draining_waits_for_admitted_socket_and_emergency_writes() {
    let (_stop, signal) = watch::channel(false);
    let access = LocalAccess::new(
        "127.0.0.1:8765".parse().unwrap(),
        ServerState::with_auth_token("secret"),
        TokenBucket::new(&RateLimit::default()).unwrap(),
        false,
        Arc::new(tempfile::tempfile().unwrap()),
        signal,
    );
    let valid = credentials("Bearer secret");
    let Ok(admitted) = access.authorize_ws_write(&valid, "s") else {
        panic!("first WebSocket command should be admitted");
    };
    let service_access = access.clone();
    let other_admitted = access.admit_emergency_write().unwrap();
    let drain = service_access.drain_detached_writes();
    tokio::pin!(drain);
    assert!(futures_util::poll!(&mut drain).is_pending());
    let rejected = access.authorize_ws_write(&valid, "s").err().unwrap();
    assert_eq!(rejected.0, StatusCode::SERVICE_UNAVAILABLE);
    assert!(access.admit_emergency_write().is_none());
    drop(admitted);
    assert!(futures_util::poll!(&mut drain).is_pending());
    drop(other_admitted);
    tokio::time::timeout(std::time::Duration::from_secs(1), drain)
        .await
        .unwrap();
}

#[tokio::test]
async fn upgraded_connections_use_selected_ownership_and_never_fall_back_after_retirement() {
    use crate::service::builtin_runtime::BuiltinRuntime;
    use crate::session_projection::{SessionProjectionPlugin, SessionProjectionService};
    use cordis_rs::Service;
    use session_management_contracts::{
        SessionProjection, SessionProjectionError, SessionProjectionReader,
    };

    struct Visibility;

    impl SessionProjectionReader for Visibility {
        fn session_visible(
            &self,
            session: &str,
            owner: Option<&str>,
        ) -> Result<bool, SessionProjectionError> {
            assert_eq!(owner, None);
            Ok(session == "selected")
        }

        fn turn_owned(&self, _: &str, _: &str) -> Result<bool, SessionProjectionError> {
            unreachable!("订阅资格只需要 Session 可见性")
        }

        fn read_session_projection(
            &self,
            _: &str,
            _: Option<&str>,
            _: &str,
        ) -> Result<Option<SessionProjection>, SessionProjectionError> {
            unreachable!("资格校验不生成快照")
        }
    }

    let mut runtime = BuiltinRuntime::new();
    let selected = runtime
        .mount_service::<_, SessionProjectionService>(SessionProjectionPlugin, Arc::new(Visibility))
        .await
        .unwrap();
    let store =
        codeagent_plugin_session_management::storage::SqliteStore::open_in_memory().unwrap();
    store.create_legacy_local_session("sqlite-only").unwrap();
    let mut state = ServerState::with_storage(store);
    state.auth_token = Some("secret".into());
    state.bind_session_projection(selected);
    let (_stop, signal) = watch::channel(false);
    let access = LocalAccess::new(
        "127.0.0.1:8765".parse().unwrap(),
        state,
        TokenBucket::new(&RateLimit::default()).unwrap(),
        false,
        Arc::new(tempfile::tempfile().unwrap()),
        signal,
    );
    let bearer = credentials("Bearer secret");
    assert!(access.authorize_ws_read(&bearer, "selected").is_ok());
    assert!(access.authorize_ws_read(&bearer, "sqlite-only").is_err());
    runtime
        .unmount(&SessionProjectionService::NAME.into())
        .await
        .unwrap();
    assert!(access.authorize_ws_read(&bearer, "selected").is_err());
    assert!(access.authorize_ws_read(&bearer, "sqlite-only").is_err());
}
