use super::*;
use axum::http::HeaderMap;
use codeagent_plugin_configuration_and_feature_flags::RateLimit;

fn credentials(token: &'static str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(header::AUTHORIZATION, token.parse().unwrap());
    headers
}

#[tokio::test]
async fn only_credential_verified_native_launchers_may_supply_trace_context() {
    for (protected, native, trusted) in [
        (true, true, true),
        (false, true, false),
        (true, false, false),
    ] {
        let state = if protected {
            ServerState::with_auth_token("secret")
        } else {
            ServerState::default()
        };
        let (_stop, signal) = watch::channel(false);
        let access = LocalAccess::new(
            "127.0.0.1:8765".parse().unwrap(),
            state,
            TokenBucket::new(&RateLimit::default()).unwrap(),
            false,
            Arc::new(tempfile::tempfile().unwrap()),
            signal,
        );
        let (mut parts, _) = axum::http::Request::get("/probe")
            .header(header::HOST, "127.0.0.1:8765")
            .header(header::AUTHORIZATION, "Bearer secret")
            .body(())
            .unwrap()
            .into_parts();
        if !native {
            parts
                .headers
                .insert("sec-fetch-mode", "cors".parse().unwrap());
        }
        let (is_native, origin) = request_source(&access, &parts.headers).unwrap();
        let route = BearerRoute::classify(&access, &parts, is_native, origin).unwrap();
        authorize_bearer(&access, &mut parts, route).await.unwrap();
        assert_eq!(
            parts.extensions.get::<TrustedTraceClient>().is_some(),
            trusted
        );
    }
}

#[tokio::test]
async fn route_count_does_not_multiply_service_ownership() {
    use crate::service::{host_activity::Monitor, stop_control};
    use axum::{middleware, routing::get};
    use tower::ServiceExt;

    let root = tempfile::tempdir().unwrap();
    let lock = Arc::new(tempfile::tempfile().unwrap());
    let (signal, shutdown) = watch::channel(false);
    let state = ServerState::with_auth_token("secret");
    let shared = Arc::downgrade(&state.app);
    let app = crate::router(state.clone());
    assert_eq!(shared.strong_count(), 2);
    let access = LocalAccess::new(
        "127.0.0.1:8765".parse().unwrap(),
        state.clone(),
        TokenBucket::new(&RateLimit::default()).unwrap(),
        false,
        lock.clone(),
        shutdown,
    );
    let monitor = Monitor {
        state,
        teams: None,
        access: access.clone(),
        background: DetachedWrites::default(),
        lock,
        config: root.path().to_owned(),
    };
    let owners = shared.strong_count();
    let control = stop_control::StopControl {
        execution_recovery: None,
        monitor: Some(monitor),
        signal,
        data_dir: root.path().to_owned(),
        boot_id: "fixture".into(),
        cursor_available: false,
        media_available: false,
        maintenance: false,
    };
    let mut routes = app.merge(stop_control::routes(control, true).into_router());
    let marker = Arc::new(37u32);
    let extensions = Arc::downgrade(&marker);
    for index in 0..256 {
        routes = routes.route(
            &format!("/probe/{index}"),
            get(
                |axum::Extension(value): axum::Extension<Arc<u32>>| async move {
                    assert_eq!(*value, 37);
                    StatusCode::NO_CONTENT
                },
            ),
        );
    }
    let routes = crate::service::serving::with_extensions(routes, move |ext| {
        ext.insert(marker.clone());
    });
    assert_eq!(extensions.strong_count(), 1);
    let routes = routes.layer(middleware::from_fn(move |req, next| {
        check(access.clone(), req, next)
    }));
    assert_eq!(shared.strong_count(), owners);
    for path in ["/probe/0", "/probe/255"] {
        let request = axum::http::Request::get(path)
            .header(header::HOST, "127.0.0.1:8765")
            .header(header::AUTHORIZATION, "Bearer secret")
            .body(axum::body::Body::empty())
            .unwrap();
        assert_eq!(
            routes.clone().oneshot(request).await.unwrap().status(),
            StatusCode::NO_CONTENT
        );
    }
    assert_eq!(shared.strong_count(), owners);
    assert_eq!(extensions.strong_count(), 1);
    drop(routes);
    assert_eq!(extensions.strong_count(), 0);
    assert_eq!(shared.strong_count(), 0);
}

#[tokio::test]
async fn live_session_visibility_is_absent_without_the_session_service() {
    let runtime = crate::service::builtin_runtime::BuiltinRuntime::new();
    let mut state = ServerState::default();
    state.bind_lifecycle_context(runtime.context());
    assert!(!session_visible(&state, "missing"));
}

#[tokio::test]
async fn live_session_visibility_resolves_the_session_service() {
    use crate::service::builtin_runtime::BuiltinRuntime;
    use codeagent_plugin_session_management::codeagent::{
        session::config::SessionConfig, session_meta::SessionMetaConfig, transcript::Transcript,
        transcript_jsonl::JsonlStoreConfig,
    };
    use codeagent_plugin_session_management::plugin::codeagent::{
        session::SessionPlugin, session_meta::SessionMetaPlugin, transcript_jsonl::TranscriptJsonl,
    };
    use context_management_contracts::session::CreateSessionParams;
    use context_management_contracts::session::service::{SessionMetaService, SessionService};
    use context_management_contracts::transcript::service::TranscriptService;

    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let config_home = directory.path().join("config");
    let mut runtime = BuiltinRuntime::new();
    runtime
        .mount_service::<_, TranscriptService>(Transcript::new(), ())
        .await
        .unwrap();
    let backend = runtime
        .context()
        .plugin(TranscriptJsonl, JsonlStoreConfig::new(config_home.clone()))
        .await
        .unwrap();
    backend.ready().await.unwrap();
    runtime
        .mount_service::<_, SessionMetaService>(
            SessionMetaPlugin,
            SessionMetaConfig {
                config_home: Some(config_home.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    runtime
        .mount_service::<_, SessionService>(
            SessionPlugin,
            SessionConfig {
                config_home,
                brand: "fixture".into(),
            },
        )
        .await
        .unwrap();
    let params = CreateSessionParams {
        cwd: Some(workspace),
        ..Default::default()
    };
    let handle = runtime
        .context()
        .get::<SessionService>()
        .unwrap()
        .call_async(move |service, _| async move { service.api.create_session(params).await })
        .await
        .unwrap()
        .unwrap();
    let session = handle.context.session_id.as_str().to_owned();
    let mut state = ServerState::default();
    state.bind_lifecycle_context(runtime.context());
    assert!(session_visible(&state, &session));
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
    let ttl = Duration::from_secs(60_u64);
    let scoped = devices
        .issue_token("fixture", &[TokenScope::ProvidersRead], ttl)
        .unwrap();
    let read = devices
        .issue_token("fixture", &[TokenScope::Read], ttl)
        .unwrap();
    let write = devices
        .issue_token("fixture", &[TokenScope::Write], ttl)
        .unwrap();
    let scoped_write = devices
        .issue_token("fixture", &[TokenScope::ProvidersWrite], ttl)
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
    let plugins = codeagent_plugin_http_server::PluginHttpRoutes::default();
    plugins
        .declare_routes(
            codeagent_plugin_model_custom::HTTP_ROUTES
                .iter()
                .chain(codeagent_plugin_model_selection::HTTP_ROUTES),
        )
        .unwrap();
    let app = crate::router(state)
        .fallback(move |request: Request| {
            let plugins = plugins.clone();
            async move { plugins.dispatch(request).await }
        })
        .layer(middleware::from_fn(move |request, next| {
            check(access.clone(), request, next)
        }));
    for (method, path, secret, expected, code) in [
        (
            Method::GET,
            "/api/v1/config/providers",
            "wrong",
            StatusCode::UNAUTHORIZED,
            "unauthorized",
        ),
        (
            Method::GET,
            "/api/v2/config/providers",
            "wrong",
            StatusCode::UNAUTHORIZED,
            "unauthorized",
        ),
        (
            Method::GET,
            "/api/v1/config/providers",
            read.expose_secret(),
            StatusCode::FORBIDDEN,
            "auth.scope_insufficient",
        ),
        (
            Method::GET,
            "/api/v1/config/providers",
            scoped.expose_secret(),
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
        ),
        (
            Method::GET,
            "/api/v2/config/providers",
            read.expose_secret(),
            StatusCode::FORBIDDEN,
            "auth.scope_insufficient",
        ),
        (
            Method::GET,
            "/api/v2/config/providers",
            scoped.expose_secret(),
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
        ),
        (
            Method::GET,
            "/api/v1/status",
            scoped.expose_secret(),
            StatusCode::UNAUTHORIZED,
            "unauthorized",
        ),
        (
            Method::GET,
            "/api/v2/config/providers/extra",
            scoped.expose_secret(),
            StatusCode::UNAUTHORIZED,
            "unauthorized",
        ),
        (
            Method::POST,
            "/api/v2/provider/auth/get",
            scoped.expose_secret(),
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
        ),
        (
            Method::PUT,
            "/api/v1/model-providers/p/credential",
            write.expose_secret(),
            StatusCode::FORBIDDEN,
            "permission_denied",
        ),
        (
            Method::PUT,
            "/api/v1/model-providers/p/credential",
            scoped_write.expose_secret(),
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
        ),
        (
            Method::PUT,
            "/api/v1/model-providers/p/credential/extra",
            scoped_write.expose_secret(),
            StatusCode::UNAUTHORIZED,
            "unauthorized",
        ),
    ] {
        let request = axum::http::Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, "127.0.0.1:8765")
            .header(header::AUTHORIZATION, format!("Bearer {secret}"))
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), expected, "{path}");
        let body = to_bytes(response.into_body(), 4096).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        if expected == StatusCode::UNAUTHORIZED {
            assert_eq!(body["error"]["code"], code);
            assert_eq!(body["error"]["error_code"], "auth.invalid_request");
        } else {
            assert_eq!(body["error"]["error_code"], code);
        }
    }
}

#[tokio::test]
async fn upgraded_connection_rechecks_access_and_uses_the_shared_write_bucket() {
    let (stop, signal) = watch::channel(false);
    let mut fixture = crate::service::session_fixture::create().await;
    let mut state = ServerState::with_auth_token("secret");
    state.bind_lifecycle_context(fixture.runtime.context());
    let access = LocalAccess::new(
        "127.0.0.1:8765".parse().unwrap(),
        state,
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
            .authorize_ws_write(&credentials("Bearer wrong"), &fixture.session)
            .err()
            .unwrap()
            .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        access
            .authorize_ws_write(&valid, "missing")
            .err()
            .unwrap()
            .0,
        StatusCode::NOT_FOUND
    );
    assert!(access.authorize_ws_write(&valid, &fixture.session).is_ok());
    let (status, issue) = access
        .clone()
        .authorize_ws_write(&valid, &fixture.session)
        .err()
        .unwrap();
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(issue.retry_after, Some(1));
    stop.send(true).unwrap();
    assert_eq!(
        access
            .authorize_ws_write(&valid, &fixture.session)
            .err()
            .unwrap()
            .0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    fixture.runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn draining_waits_for_admitted_socket_and_emergency_writes() {
    let (_stop, signal) = watch::channel(false);
    let mut fixture = crate::service::session_fixture::create().await;
    let mut state = ServerState::with_auth_token("secret");
    state.bind_lifecycle_context(fixture.runtime.context());
    let access = LocalAccess::new(
        "127.0.0.1:8765".parse().unwrap(),
        state,
        TokenBucket::new(&RateLimit::default()).unwrap(),
        false,
        Arc::new(tempfile::tempfile().unwrap()),
        signal,
    );
    let valid = credentials("Bearer secret");
    let Ok(admitted) = access.authorize_ws_write(&valid, &fixture.session) else {
        panic!("first WebSocket command should be admitted");
    };
    let service_access = access.clone();
    let other_admitted = access.admit_emergency_write().unwrap();
    let drain = service_access.drain_detached_writes();
    tokio::pin!(drain);
    assert!(futures_util::poll!(&mut drain).is_pending());
    let rejected = access
        .authorize_ws_write(&valid, &fixture.session)
        .err()
        .unwrap();
    assert_eq!(rejected.0, StatusCode::SERVICE_UNAVAILABLE);
    assert!(access.admit_emergency_write().is_none());
    drop(admitted);
    assert!(futures_util::poll!(&mut drain).is_pending());
    drop(other_admitted);
    tokio::time::timeout(std::time::Duration::from_secs(1), drain)
        .await
        .unwrap();
    fixture.runtime.shutdown().await.unwrap();
}

/// 只读旁路端点（建议 / 回顾）按契约声明为 `sessions:read`：只读令牌必须能调用它们，
/// 而通用「POST 需要写作用域」的规则仍要挡住真正的写端点（优化）。
#[tokio::test]
async fn read_scope_reaches_the_read_only_side_channels_but_not_prompt_optimization() {
    use axum::{body::Body, middleware};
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
    let read = devices
        .issue_token("fixture", &[TokenScope::Read], ttl)
        .unwrap();
    let write = devices
        .issue_token("fixture", &[TokenScope::Write], ttl)
        .unwrap();
    let mut state = ServerState::with_storage(store);
    state.devices = Some(devices);
    let (_stop, shutdown) = watch::channel(false);
    let access = LocalAccess::new(
        "127.0.0.1:8765".parse().unwrap(),
        state,
        TokenBucket::new(&RateLimit::default()).unwrap(),
        false,
        Arc::new(tempfile::tempfile().unwrap()),
        shutdown,
    );
    // 挂上三条真实路由模式：作用域判定依赖 MatchedPath，未匹配的路径无法证明分类正确。
    let app = axum::Router::new()
        .route(
            "/api/v2/global/optimize-prompt",
            axum::routing::post(|| async { "optimized" }),
        )
        .route(
            "/api/v2/session/{sessionID}/suggestion",
            axum::routing::post(|| async { "suggested" }),
        )
        .route(
            "/api/v2/session/{sessionID}/recap",
            axum::routing::post(|| async { "recapped" }),
        )
        .layer(middleware::from_fn(move |request, next| {
            check(access.clone(), request, next)
        }));
    for (path, secret, expected) in [
        (
            "/api/v2/session/00000000-0000-0000-0000-000000000000/suggestion",
            read.expose_secret(),
            StatusCode::OK,
        ),
        (
            "/api/v2/session/00000000-0000-0000-0000-000000000000/recap",
            read.expose_secret(),
            StatusCode::OK,
        ),
        (
            "/api/v2/global/optimize-prompt",
            read.expose_secret(),
            // 通用路由的作用域不足统一由 `identify_bearer` 返回 None，落到 401。
            StatusCode::UNAUTHORIZED,
        ),
        (
            "/api/v2/global/optimize-prompt",
            write.expose_secret(),
            StatusCode::OK,
        ),
    ] {
        let request = axum::http::Request::post(path)
            .header(header::HOST, "127.0.0.1:8765")
            .header(header::AUTHORIZATION, format!("Bearer {secret}"))
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), expected, "路径 {path}");
    }
}
