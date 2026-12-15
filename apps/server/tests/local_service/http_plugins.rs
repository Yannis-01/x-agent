#[path = "../../../../examples/plugins/http/custom-route/plugin.rs"]
mod custom_route;
#[path = "../../../../crates/core/plugins/interfaces-and-services/sdk-integration/tests/support/question_routes.rs"]
mod question_routes;
use super::{TOKEN, get, loopback, request};
use axum::response::IntoResponse;
use codeagent_plugin_http_server::{
    ApiError, ApiErrorCode, HttpRegistrar, Method, OriginalUri, Path, RequestDirectory, StatusCode,
};
use cordis_rs::{FiberState, InjectSpec, Plugin, PluginRunContext};
use core_bootstrap::LocalService;
use core_contracts::PluginId;
use std::{convert::Infallible, io, sync::Arc, time::Duration};
use tokio::{
    sync::{Notify, Semaphore, oneshot},
    time::timeout,
};

#[derive(Clone)]
struct WebhookPlugin {
    registered: Arc<Notify>,
    finish_apply: Arc<Semaphore>,
}

impl Plugin for WebhookPlugin {
    type Config = (HttpRegistrar, bool);
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.webhook"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, (http, fail): &Self::Input) -> io::Result<()> {
        http.register(
            &ctx,
            Method::POST,
            "/webhook/{provider}",
            |Path(provider): Path<String>| async move { provider },
        )?;
        http.register(&ctx, Method::POST, "/health", || async {
            StatusCode::NO_CONTENT
        })?;
        http.register(&ctx, Method::GET, "/webhook-missing", || async {
            (
                StatusCode::NOT_FOUND,
                axum::Json(serde_json::json!({"plugin": "missing"})),
            )
        })?;
        http.register(&ctx, Method::GET, "/webhook-missing-text", || async {
            (StatusCode::NOT_FOUND, "plugin resource missing")
        })?;
        http.register(&ctx, Method::GET, "/webhook-missing-api", || async {
            Err::<StatusCode, _>(ApiError::not_found(
                "webhook.record_not_found",
                "Webhook record not found",
            ))
        })?;
        http.register(
            &ctx,
            Method::GET,
            "/api/v2/workspaces/{id}",
            |OriginalUri(uri): OriginalUri| async move {
                let error = ApiError::new(
                    StatusCode::NOT_FOUND,
                    ApiErrorCode::NotFound,
                    "Workspace not found",
                )
                .unwrap()
                .with_request_path(uri.path());
                Err::<StatusCode, _>(error)
            },
        )?;
        http.register(
            &ctx,
            Method::GET,
            "/plugin-directory",
            |directory: RequestDirectory| async move {
                directory.as_path().to_string_lossy().into_owned()
            },
        )?;
        http.register(
            &ctx,
            Method::GET,
            "/plugin-directory/{session}",
            |directory: RequestDirectory| async move {
                directory.as_path().to_string_lossy().into_owned()
            },
        )?;
        http.register(
            &ctx,
            Method::GET,
            "/internal/questions/pending",
            |OriginalUri(uri): OriginalUri| async move {
                let item = serde_json::json!({"id":"q1","sessionID":"s1","questions":[]});
                let mut pending = vec![item];
                let range = match uri.query() {
                    Some("scope=main") => {
                        return axum::Json(serde_json::json!({"pending": []})).into_response();
                    }
                    Some("scope=partial") => "items 0-0/3",
                    Some("scope=unknown") => "items 5-5/*",
                    Some("scope=malformed") => "items invalid",
                    Some("scope=mismatch") => {
                        pending.clear();
                        "items 0-9/20"
                    }
                    Some("scope=reversed") => "items 1-0/3",
                    Some("scope=outside") => "items 3-3/3",
                    Some("scope=overflow") => "items 0-18446744073709551615/*",
                    Some("scope=bytes") => "bytes 0-13/30",
                    _ => return StatusCode::NOT_FOUND.into_response(),
                };
                (
                    StatusCode::PARTIAL_CONTENT,
                    [("content-range", range)],
                    axum::Json(serde_json::json!({"pending": pending})),
                )
                    .into_response()
            },
        )?;
        http.register(
            &ctx,
            Method::DELETE,
            "/internal/questions/{ticket}",
            |Path(ticket): Path<String>| async move {
                match ticket.as_str() {
                    "completed" => StatusCode::NO_CONTENT.into_response(),
                    "closed" => (
                        StatusCode::CONFLICT,
                        [
                            ("x-question-error", "closed"),
                            ("content-type", "application/json"),
                        ],
                        r#"{ "reason": "already closed" }"#,
                    )
                        .into_response(),
                    _ => StatusCode::NOT_FOUND.into_response(),
                }
            },
        )?;
        if *fail {
            return Err(io::Error::other("test initialization failed"));
        }
        self.registered.notify_one();
        self.finish_apply.acquire().await.unwrap().forget();
        Ok(())
    }
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn http_routes_follow_a_cordis_plugin_on_the_running_listener() {
    let directory = tempfile::tempdir().unwrap();
    const SESSION: &str = "01234567-89ab-cdef-0123-456789abcdef";
    let mut service = LocalService::open(directory.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let adapter = service
        .mount_plugin(
            PluginId::from("test.question-routes"),
            codeagent_plugin_sdk_integration::plugin::sdk_http_adapter::SdkHttpAdapterPlugin,
            question_routes::routes(),
        )
        .await
        .unwrap();
    assert_eq!(adapter.ready().await.unwrap().state, FiberState::Active);
    let plugin = WebhookPlugin {
        registered: Arc::new(Notify::new()),
        finish_apply: Arc::new(Semaphore::new(1)),
    };
    let failed = service
        .mount_http_plugin(PluginId::from("failed-webhook"), plugin.clone(), |http| {
            (http, true)
        })
        .await
        .unwrap();
    assert!(matches!(
        failed.ready().await,
        Err(cordis_rs::LifecycleError::ActivationFailed(_))
    ));

    let fiber = service
        .mount_http_plugin(PluginId::from("webhook"), plugin.clone(), |http| {
            (http, false)
        })
        .await
        .unwrap();
    assert_eq!(fiber.ready().await.unwrap().state, FiberState::Active);
    plugin.registered.notified().await;

    // An equivalent template and method cannot be registered by a second plugin.
    let duplicate = service
        .mount_http_plugin(
            PluginId::from("duplicate-webhook"),
            plugin.clone(),
            |http| (http, false),
        )
        .await
        .unwrap();
    assert!(matches!(
        duplicate.ready().await,
        Err(cordis_rs::LifecycleError::ActivationFailed(_))
    ));

    let addr = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let serve = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let authorized = format!("Authorization: Bearer {TOKEN}\r\n");
    let questions = "/api/v2/question?workspace=main";
    assert!(get(addr, questions, "").await.starts_with("HTTP/1.1 401"));
    let listed = get(addr, questions, &authorized).await;
    assert!(listed.starts_with("HTTP/1.1 200"), "{listed}");
    assert!(listed.ends_with("[]"), "{listed}");
    let rejected = request(
        addr,
        "POST",
        "/api/v2/question/completed/reject",
        &authorized,
        "",
    )
    .await;
    assert!(rejected.starts_with("HTTP/1.1 200"), "{rejected}");
    assert_eq!(rejected.split_once("\r\n\r\n").unwrap().1, "true");
    let partial = get(addr, "/api/v2/question?workspace=partial", &authorized).await;
    let (headers, body) = partial.split_once("\r\n\r\n").unwrap();
    assert!(headers.starts_with("HTTP/1.1 206"), "{partial}");
    assert!(
        headers
            .to_ascii_lowercase()
            .lines()
            .any(|line| line == "content-range: items 0-0/3")
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(body).unwrap(),
        serde_json::json!([{"id":"q1","sessionID":"s1","questions":[]}])
    );
    let unknown = get(addr, "/api/v2/question?workspace=unknown", &authorized).await;
    assert!(unknown.starts_with("HTTP/1.1 206"), "{unknown}");
    assert!(
        unknown
            .to_ascii_lowercase()
            .lines()
            .any(|line| line == "content-range: items 5-5/*")
    );
    for scope in [
        "malformed",
        "mismatch",
        "reversed",
        "outside",
        "overflow",
        "bytes",
    ] {
        let response = get(
            addr,
            &format!("/api/v2/question?workspace={scope}"),
            &authorized,
        )
        .await;
        assert!(response.starts_with("HTTP/1.1 502"), "{scope}: {response}");
    }
    let conflict = request(
        addr,
        "POST",
        "/api/v2/question/closed/reject",
        &authorized,
        "",
    )
    .await;
    let (headers, body) = conflict.split_once("\r\n\r\n").unwrap();
    assert!(headers.starts_with("HTTP/1.1 409"), "{conflict}");
    assert!(
        headers
            .to_ascii_lowercase()
            .lines()
            .any(|line| line == "x-question-error: closed")
    );
    assert_eq!(body, r#"{ "reason": "already closed" }"#);
    let path = "/webhook/github";

    assert!(
        request(addr, "POST", path, "", "")
            .await
            .starts_with("HTTP/1.1 401")
    );
    let response = request(addr, "POST", path, &authorized, "").await;
    assert!(response.starts_with("HTTP/1.1 200"));
    assert!(response.ends_with("github"));
    assert!(
        request(addr, "POST", "/health", &authorized, "")
            .await
            .starts_with("HTTP/1.1 204")
    );
    assert!(get(addr, "/health", "").await.starts_with("HTTP/1.1 200"));

    let missing = get(addr, "/webhook-missing", &authorized).await;
    assert!(missing.starts_with("HTTP/1.1 404"));
    assert!(missing.ends_with(r#"{"plugin":"missing"}"#));
    let missing_text = get(addr, "/webhook-missing-text", &authorized).await;
    assert!(missing_text.starts_with("HTTP/1.1 404"));
    assert!(missing_text.ends_with("plugin resource missing"));
    let api_error = get(addr, "/webhook-missing-api", &authorized).await;
    assert!(api_error.starts_with("HTTP/1.1 404"));
    let (_, body) = api_error.split_once("\r\n\r\n").unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(body).unwrap(),
        serde_json::json!({"error": {
            "code": "not_found",
            "error_code": "webhook.record_not_found",
            "message": "Webhook record not found"
        }})
    );
    let missing_workspace = get(addr, "/api/v2/workspaces/missing", &authorized).await;
    assert!(missing_workspace.starts_with("HTTP/1.1 404"));
    let (_, body) = missing_workspace.split_once("\r\n\r\n").unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(body).unwrap(),
        serde_json::json!({"error": {
            "code": "not_found",
            "error_code": "workspace.not_found",
            "message": "Workspace not found"
        }})
    );
    let wrong_method = request(addr, "PUT", "/health", &authorized, "").await;
    assert!(wrong_method.contains(r#""code":"invalid_request""#));
    assert!(wrong_method.to_ascii_lowercase().contains("allow:"));

    let expected = std::env::current_dir().unwrap().join("explicit");
    let query = get(
        addr,
        "/plugin-directory?directory=explicit&workspace=ignored",
        &authorized,
    )
    .await;
    assert!(query.starts_with("HTTP/1.1 200"));
    assert!(query.ends_with(expected.to_str().unwrap()));
    let headers = format!("{authorized}x-codeagent-directory: some%20directory\r\n");
    let header = get(addr, "/plugin-directory?workspace=ignored", &headers).await;
    assert!(header.starts_with("HTTP/1.1 200"));
    assert!(
        header.ends_with(
            std::env::current_dir()
                .unwrap()
                .join("some directory")
                .to_str()
                .unwrap()
        )
    );
    let workspace = get(
        addr,
        "/plugin-directory?workspace=directory-test",
        &authorized,
    )
    .await;
    assert!(workspace.starts_with("HTTP/1.1 200"));
    let startup_directory = std::env::current_dir().unwrap();
    assert!(workspace.ends_with(startup_directory.to_str().unwrap()));
    let session = get(addr, &format!("/plugin-directory/{SESSION}"), &authorized).await;
    assert!(session.starts_with("HTTP/1.1 200"));
    assert!(session.ends_with(startup_directory.to_str().unwrap()));
    let invalid = get(
        addr,
        "/plugin-directory?directory=%2e%2e%2foutside",
        &authorized,
    )
    .await;
    assert!(invalid.starts_with("HTTP/1.1 400"));
    assert!(invalid.contains(r#""code":"invalid_request""#));
    let unrelated = request(
        addr,
        "POST",
        "/webhook/github?directory=..",
        &authorized,
        "",
    )
    .await;
    assert!(unrelated.starts_with("HTTP/1.1 200"));

    let restart = {
        let fiber = fiber.clone();
        tokio::spawn(async move { fiber.restart().await })
    };
    timeout(Duration::from_secs(5), plugin.registered.notified())
        .await
        .unwrap();
    assert!(
        request(addr, "POST", path, &authorized, "")
            .await
            .starts_with("HTTP/1.1 404")
    );
    plugin.finish_apply.add_permits(1);
    assert_eq!(restart.await.unwrap().unwrap().state, FiberState::Active);
    assert!(
        request(addr, "POST", path, &authorized, "")
            .await
            .starts_with("HTTP/1.1 200")
    );
    assert!(fiber.dispose().await.unwrap().cleanup_failures.is_empty());
    let response = request(addr, "POST", path, &authorized, "").await;
    assert!(response.starts_with("HTTP/1.1 404"));
    assert!(response.contains("application/json; charset=utf-8"));
    assert!(response.contains(r#""error_code":"server.route_not_found""#));

    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), serve)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn custom_route_estimate_validates_input_and_retires_on_the_running_service() {
    let directory = tempfile::tempdir().unwrap();
    let mut service = LocalService::open(directory.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let estimate = service
        .mount_plugin(
            PluginId::from("tutorial.custom-http"),
            custom_route::HttpExample,
            (),
        )
        .await
        .unwrap();
    estimate.ready().await.unwrap();
    use codeagent_plugin_sdk_integration::plugin::sdk_http_adapter::{
        ForwardRoute, SdkHttpAdapterPlugin,
    };
    let adapter = service
        .mount_plugin(
            PluginId::from("test.estimate-adapter"),
            SdkHttpAdapterPlugin,
            vec![ForwardRoute::alias(
                Method::POST,
                "/api/v2/sdk-estimate/{project}",
                Method::POST,
                "/api/v2/plugin-demo/projects/{project}/estimate",
            )],
        )
        .await
        .unwrap();
    adapter.ready().await.unwrap();
    let addr = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let serve = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let authorized = format!("Authorization: Bearer {TOKEN}\r\n");
    let estimate_path = "/api/v2/plugin-demo/projects/alpha/estimate";
    let json_headers = format!("{authorized}Content-Type: application/json\r\n");
    let input = r#"{"hours":3,"hourly_rate_cents":12500}"#;
    assert!(
        request(addr, "POST", estimate_path, "", "")
            .await
            .starts_with("HTTP/1.1 401")
    );
    let result = request(addr, "POST", estimate_path, &json_headers, input).await;
    assert!(result.starts_with("HTTP/1.1 200"));
    assert!(result.contains("application/json; charset=utf-8"));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(result.split_once("\r\n\r\n").unwrap().1)
            .unwrap(),
        serde_json::json!({"project":"alpha","total_cents":37500})
    );
    let detailed_path = format!("{estimate_path}?include_details=true");
    let result = request(addr, "POST", &detailed_path, &json_headers, input).await;
    assert!(result.starts_with("HTTP/1.1 200"));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(result.split_once("\r\n\r\n").unwrap().1)
            .unwrap(),
        serde_json::json!({"project":"alpha","total_cents":37500,"details":{"hours":3,"hourly_rate_cents":12500}})
    );
    let invalid_query = format!("{estimate_path}?include_details=maybe");
    assert!(
        request(addr, "POST", &invalid_query, &json_headers, input)
            .await
            .starts_with("HTTP/1.1 400")
    );
    let wrong_types = serde_json::json!({"hours":"three","hourly_rate_cents":10});
    let direct = request(
        addr,
        "POST",
        estimate_path,
        &json_headers,
        &wrong_types.to_string(),
    )
    .await;
    assert!(direct.starts_with("HTTP/1.1 400"));
    let direct_error: codeagent_sdk::ErrorEnvelope =
        serde_json::from_str(direct.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(direct_error.error.code, "invalid_request");
    let mut options =
        codeagent_sdk::ClientOptions::new(format!("http://{addr}"), "test.estimate", "test-key");
    options.auth_token = Some(TOKEN.into());
    let sdk = codeagent_sdk::create_code_agent_client_fetch(options)
        .await
        .unwrap();
    for path in [
        "/plugin-demo/projects/alpha/estimate",
        "/sdk-estimate/alpha",
    ] {
        let Err(codeagent_sdk::SdkError::Api { status, envelope }) = sdk
            .request_checked(Method::POST, path, None, Some(&wrong_types), None)
            .await
        else {
            panic!("expected a typed SDK error for {path}")
        };
        assert_eq!(status, 400);
        assert_eq!(envelope.error.code, direct_error.error.code);
        assert_eq!(envelope.error.error_code, direct_error.error.error_code);
        assert_eq!(envelope.error.message, direct_error.error.message);
        assert_eq!(envelope.error.details, direct_error.error.details);
    }
    for invalid in [
        r#"{"hours":0,"hourly_rate_cents":10}"#,
        r#"{"hours":2,"hourly_rate_cents":18446744073709551615}"#,
    ] {
        let result = request(addr, "POST", estimate_path, &json_headers, invalid).await;
        assert!(
            result.starts_with("HTTP/1.1 400") && result.contains("plugin_demo.invalid_estimate")
        );
    }
    assert!(
        request(addr, "POST", estimate_path, &json_headers, "{")
            .await
            .starts_with("HTTP/1.1 400")
    );
    assert!(
        request(addr, "POST", estimate_path, &authorized, input)
            .await
            .starts_with("HTTP/1.1 415")
    );
    estimate.dispose().await.unwrap();
    let result = request(addr, "POST", estimate_path, &json_headers, input).await;
    assert!(result.starts_with("HTTP/1.1 404") && result.contains("server.route_not_found"));
    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), serve)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn retiring_edge_leaves_an_independent_http_route_on_the_same_listener() {
    use axum::{Router, routing::get as get_route};
    use codeagent_plugin_http_server::HttpServerPlugin;
    use codeagent_plugin_sdk_integration::edge::EdgePlugin;
    use cordis_rs::Runtime;
    use core_runtime_services::{edge::EdgeService, http_server::HttpServerService};

    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let example = ctx.plugin(custom_route::HttpExample, ()).await.unwrap();
    assert_eq!(example.ready().await.unwrap().state, FiberState::Pending);
    let http = ctx
        .plugin(HttpServerPlugin::bind(loopback()).unwrap(), ())
        .await
        .unwrap();
    http.ready().await.unwrap();
    assert_eq!(example.ready().await.unwrap().state, FiberState::Active);
    http.dispose().await.unwrap();
    assert_eq!(example.ready().await.unwrap().state, FiberState::Pending);
    let http = ctx
        .plugin(HttpServerPlugin::bind(loopback()).unwrap(), ())
        .await
        .unwrap();
    http.ready().await.unwrap();
    assert_eq!(example.ready().await.unwrap().state, FiberState::Active);
    let server = ctx
        .get::<HttpServerService>()
        .unwrap()
        .call(|service, _| service.0.clone())
        .unwrap();
    let addr = server.local_addr().unwrap();
    let (registrar, mount) = server.registrar().unwrap();
    let webhook = Arc::new(
        ctx.plugin(
            WebhookPlugin {
                registered: Arc::new(Notify::new()),
                finish_apply: Arc::new(Semaphore::new(1)),
            },
            (registrar, false),
        )
        .await
        .unwrap(),
    );
    mount.bind(&webhook);
    webhook.ready().await.unwrap();

    let edge = ctx.plugin(EdgePlugin, ()).await.unwrap();
    edge.ready().await.unwrap();
    let builtin = ctx
        .get::<EdgeService>()
        .unwrap()
        .call(|edge, _| {
            edge.protect(
                Router::new().route("/edge", get_route(|| async { StatusCode::NO_CONTENT })),
            )
        })
        .unwrap();
    let router = server.clone().with_plugin_routes(builtin);
    let serving =
        tokio::spawn(async move { server.serve(router, Box::pin(std::future::pending())).await });

    assert!(get(addr, "/edge", "").await.starts_with("HTTP/1.1 204"));
    edge.dispose().await.unwrap();
    assert!(get(addr, "/edge", "").await.starts_with("HTTP/1.1 503"));
    let response = request(addr, "POST", "/webhook/github", "", "").await;
    assert!(response.starts_with("HTTP/1.1 200"));
    assert!(response.ends_with("github"));
    let path = "/api/v2/plugin-demo/missing";
    assert!(
        get(addr, path, "")
            .await
            .contains("plugin_demo.record_not_found")
    );
    example.dispose().await.unwrap();
    assert!(get(addr, path, "").await.contains("server.route_not_found"));
    webhook.dispose().await.unwrap();
    assert!(
        request(addr, "POST", "/webhook/github", "", "")
            .await
            .starts_with("HTTP/1.1 404")
    );
    http.dispose().await.unwrap();
    timeout(Duration::from_secs(3), serving)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}
