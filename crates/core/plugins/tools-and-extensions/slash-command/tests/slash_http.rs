//! 通过真实插件路由验证斜杠命令查询与会话命令入口的身份边界、响应形状
//! 和对话运行时缺席时的回答。

use agent_plugin_http::RequestDirectory;
use axum::{Router, body::Body, extract::Request, http::StatusCode, response::Response};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{FiberState, Runtime, ServiceVisibility};
use core_runtime_services::http_server::{HttpServerService, RequestPrincipal};
use serde_json::Value;
use skill_command_contracts::{
    SlashCommandContext, SlashCommandError, SlashCommandHandler, SlashCommandRegistryService,
    SlashCommandResult,
};
use std::{future::Future, pin::Pin, sync::Arc};
use tower::ServiceExt;

struct Echo;

impl SlashCommandHandler for Echo {
    fn execute<'a>(
        &'a self,
        raw_args: &'a str,
        _context: &'a SlashCommandContext<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<SlashCommandResult, SlashCommandError>> + Send + 'a>>
    {
        Box::pin(async move { Ok(SlashCommandResult::Text(format!("echo:{raw_args}"))) })
    }
}

struct Submit;

impl SlashCommandHandler for Submit {
    fn execute<'a>(
        &'a self,
        _raw_args: &'a str,
        _context: &'a SlashCommandContext<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<SlashCommandResult, SlashCommandError>> + Send + 'a>>
    {
        Box::pin(async move { Ok(SlashCommandResult::Submit("body".to_owned())) })
    }
}

async fn start() -> (Runtime, Router) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let http = context
        .plugin(
            codeagent_plugin_http_server::HttpServerPlugin::bind(
                "127.0.0.1:0".parse().expect("loopback address"),
            )
            .expect("reserve the loopback port"),
            (),
        )
        .await
        .expect("HTTP server plugin");
    http.ready().await.expect("HTTP server ready");

    let plugin = context
        .plugin(codeagent_plugin_slash_command::SlashCommandPlugin, ())
        .await
        .expect("slash command plugin");
    plugin.ready().await.expect("slash command plugin ready");
    assert_eq!(plugin.state().state, FiberState::Active);

    let router = context
        .reflect()
        .get::<HttpServerService>(ServiceVisibility::Published)
        .expect("HTTP service lookup")
        .expect("HTTP service published")
        .0
        .clone()
        .with_plugin_routes(Router::new());
    (runtime, router)
}

fn registry(runtime: &Runtime) -> Arc<SlashCommandRegistryService> {
    runtime
        .context()
        .reflect()
        .get::<SlashCommandRegistryService>(ServiceVisibility::Published)
        .expect("registry lookup")
        .expect("registry published")
}

async fn call(
    router: &Router,
    method: &str,
    uri: &str,
    principal: Option<RequestPrincipal>,
    body: Option<&str>,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(body.map_or_else(Body::empty, |body| Body::from(body.to_owned())))
        .expect("valid request");
    RequestDirectory::insert(request.extensions_mut(), std::env::current_dir().ok(), None);
    if let Some(principal) = principal {
        request.extensions_mut().insert(principal);
    }
    let response = router
        .clone()
        .oneshot(request)
        .await
        .expect("route answers");
    let status = response.status();
    (status, body_json(response).await)
}

async fn body_json(response: Response) -> Value {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read the body");
    if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).expect("body is JSON")
    }
}

#[tokio::test]
async fn slash_list_requires_a_principal_on_both_versions() {
    let (_runtime, router) = start().await;

    for path in ["/api/v1/slash-command", "/api/v2/slash-command"] {
        let (status, body) = call(&router, "GET", path, None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}: {body}");
        assert_eq!(body["code"], "permission_denied");

        let (status, body) = call(
            &router,
            "GET",
            path,
            Some(RequestPrincipal::Device {
                owner_id: "local-user".to_owned(),
            }),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        assert!(body.is_array(), "{path} returns a bare array: {body}");
        assert!(
            body.as_array()
                .unwrap()
                .iter()
                .any(|command| command["name"] == "reload"),
            "the built-in /reload is listed: {body}"
        );
    }
}

#[tokio::test]
async fn session_command_returns_a_text_message() {
    let (runtime, router) = start().await;
    let registry = registry(&runtime);
    let _echo = registry
        .register("echo", "Echo the arguments", &[], Arc::new(Echo))
        .unwrap();

    let (status, body) = call(
        &router,
        "POST",
        "/api/v2/session/session-1/command",
        Some(RequestPrincipal::Launcher),
        Some(r#"{"command":"echo","arguments":"hello"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["info"]["sessionID"], "session-1");
    assert_eq!(body["info"]["role"], "assistant");
    assert_eq!(body["parts"][0]["type"], "text");
    assert_eq!(body["parts"][0]["text"], "echo:hello");
}

#[tokio::test]
async fn session_command_maps_unknown_commands_and_requires_a_principal() {
    let (_runtime, router) = start().await;

    let (status, body) = call(
        &router,
        "POST",
        "/api/v2/session/session-1/command",
        Some(RequestPrincipal::Launcher),
        Some(r#"{"command":"missing"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "not_found");

    let (status, body) = call(
        &router,
        "POST",
        "/api/v2/session/session-1/command",
        None,
        Some(r#"{"command":"missing"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["code"], "permission_denied");
}

#[tokio::test]
async fn session_command_reports_a_missing_conversation_runtime() {
    let (runtime, router) = start().await;
    let registry = registry(&runtime);
    let _submit = registry
        .register("submit", "Submit a prompt", &[], Arc::new(Submit))
        .unwrap();

    let (status, body) = call(
        &router,
        "POST",
        "/api/v2/session/session-1/command",
        Some(RequestPrincipal::Launcher),
        Some(r#"{"command":"submit"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["code"], "unavailable");
}
