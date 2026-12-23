//! 通过真实插件路由验证命令接口的身份边界、v1/v2 响应形状和删除结果。
//!
//! 命令目录由技能插件提供：这里挂载带有命令配置的技能插件，路由表里同时
//! 有技能的接口，下面只调用命令的接口。

// 这套测试不列出注册表里的名称，共用模块里过滤名称的函数在这里用不到。
#[allow(dead_code)]
#[path = "support/mod.rs"]
mod support;

use agent_plugin_http::RequestDirectory;
use axum::{Router, body::Body, extract::Request, http::StatusCode, response::Response};
use codeagent_plugin_skill_management::SkillPlugin;
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{FiberState, Runtime, ServiceVisibility};
use core_runtime_services::http_server::{HttpServerService, RequestPrincipal};
use serde_json::{Value, json};
use tower::ServiceExt;

fn write_command(root: &std::path::Path, name: &str, description: &str) {
    std::fs::write(
        root.join(format!("{name}.md")),
        format!("---\ndescription: {description}\n---\nBody.\n"),
    )
    .unwrap();
}

async fn start(user: &std::path::Path, project: &std::path::Path) -> (Runtime, Router) {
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
        .plugin(SkillPlugin, support::command_only(user, project))
        .await
        .expect("skill plugin with the command catalogue");
    plugin
        .ready()
        .await
        .expect("skill plugin with the command catalogue ready");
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
async fn command_list_requires_a_principal_on_both_versions() {
    let user = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    write_command(user.path(), "review", "review it");
    // 命令定义钩子在挂载时收集一次清单；夹具必须在挂载前就位，避免把
    // 挂载后新增的命令误判为“被钩子删除”。
    let (_runtime, router) = start(user.path(), project.path()).await;

    for path in ["/api/v1/command", "/api/v2/command"] {
        let (status, body) = call(&router, "GET", path, None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}: {body}");
        assert_eq!(body["error"]["code"], "unauthorized");
        assert_eq!(body["error"]["error_code"], "auth.invalid_request");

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
        assert_eq!(body[0]["name"], "review");
        assert!(
            user.path().join("review.md").exists(),
            "the fixture survives the list call"
        );
        assert_eq!(body[0]["type"], "prompt");
        assert_eq!(body[0]["source"], "command");
    }
}

#[tokio::test]
async fn command_aggregate_and_v2_detail_keep_their_shapes() {
    let user = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    write_command(user.path(), "review", "review it");
    std::fs::create_dir_all(user.path().join("team")).unwrap();
    std::fs::write(
        user.path().join("team/fix.md"),
        "---\ndescription: fix it\n---\nFix.\n",
    )
    .unwrap();
    let (_runtime, router) = start(user.path(), project.path()).await;

    let (status, aggregate) = call(
        &router,
        "GET",
        "/api/v1/commands",
        Some(RequestPrincipal::Launcher),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{aggregate}");
    assert_eq!(aggregate["commands"].as_array().unwrap().len(), 2);
    assert_eq!(aggregate["market_commands"], json!([]));

    let (status, detail) = call(
        &router,
        "GET",
        "/api/v2/command/team:fix/detail",
        Some(RequestPrincipal::Launcher),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["commandId"], "team:fix");
    assert_eq!(detail["description"], "fix it");
    assert!(detail["location"].as_str().unwrap().ends_with("fix.md"));

    let (status, detail) = call(
        &router,
        "GET",
        "/api/v2/command/missing/detail",
        Some(RequestPrincipal::Launcher),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail, Value::Null);

    let (status, all) = call(
        &router,
        "GET",
        "/api/v2/command/all",
        Some(RequestPrincipal::Launcher),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{all}");
    assert!(all.is_array());
    assert_eq!(all.as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn command_delete_removes_the_file_and_v2_returns_its_path() {
    let user = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    write_command(user.path(), "review", "review it");
    let (_runtime, router) = start(user.path(), project.path()).await;

    let (status, body) = call(
        &router,
        "DELETE",
        "/api/v2/command/review",
        Some(RequestPrincipal::Launcher),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body["path"].as_str().unwrap().ends_with("review.md"),
        "{body}"
    );
    assert!(!user.path().join("review.md").exists());

    let (status, body) = call(
        &router,
        "DELETE",
        "/api/v2/command/review",
        Some(RequestPrincipal::Launcher),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], "not_found");
    assert_eq!(body["error"]["error_code"], "session.not_found");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("review")
    );

    let (status, body) = call(&router, "DELETE", "/api/v1/command/review", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["error"]["code"], "unauthorized");
    assert_eq!(body["error"]["error_code"], "auth.invalid_request");
}

/// 问题 #79：清单和详情里的 `template` 是命令的正文，不含文件头。
/// 问题 #113：v2 的详情还带有 `id`、`name`、`scope` 和 `template`。
#[tokio::test]
async fn command_list_and_detail_carry_the_body_as_template() {
    let user = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::write(
        user.path().join("probe.md"),
        "---\ndescription: probe it\nargument-hint: [message]\n---\n\nProbe body: $ARGUMENTS\n",
    )
    .unwrap();
    let (_runtime, router) = start(user.path(), project.path()).await;

    for path in [
        "/api/v1/command",
        "/api/v2/command",
        "/api/v1/commands",
        "/api/v2/command/all",
    ] {
        let (status, body) =
            call(&router, "GET", path, Some(RequestPrincipal::Launcher), None).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        let items = if path == "/api/v1/commands" {
            body["commands"]
                .as_array()
                .expect("aggregate lists commands")
        } else {
            body.as_array().expect("bare array")
        };
        assert_eq!(items.len(), 1, "{path}: {body}");
        assert_eq!(items[0]["name"], "probe", "{path}");
        assert_eq!(items[0]["template"], "Probe body: $ARGUMENTS", "{path}");
        assert_eq!(items[0]["description"], "probe it", "{path}");
    }

    // The v1 detail returns the list item's contract type (`CommandInfo`), so
    // it carries the body too. The v2 detail carries the metadata and the
    // same `id`, `name`, `scope` and `template` as the list item (issue #113).
    let (status, body) = call(
        &router,
        "GET",
        "/api/v1/command/probe",
        Some(RequestPrincipal::Launcher),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["template"], "Probe body: $ARGUMENTS");

    let (status, body) = call(
        &router,
        "GET",
        "/api/v2/command/probe/detail",
        Some(RequestPrincipal::Launcher),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["commandId"], "probe");
    assert_eq!(body["id"], "probe", "{body}");
    assert_eq!(body["name"], "probe", "{body}");
    assert_eq!(body["scope"], "global", "{body}");
    assert_eq!(body["template"], "Probe body: $ARGUMENTS", "{body}");
}

#[tokio::test]
async fn v1_detail_and_delete_use_the_same_decoded_command_name() {
    let user = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    write_command(user.path(), "safe-edit", "Edit with care.");
    let (_runtime, router) = start(user.path(), project.path()).await;
    let path = "/api/v1/command/safe%2Dedit";

    let (status, detail) = call(&router, "GET", path, Some(RequestPrincipal::Launcher), None).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["name"], "safe-edit");

    let (status, removed) = call(
        &router,
        "DELETE",
        path,
        Some(RequestPrincipal::Launcher),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{removed}");
    assert_eq!(
        removed,
        json!({"success": true, "message": "command safe-edit removed"})
    );
    assert!(!user.path().join("safe-edit.md").exists());
}
