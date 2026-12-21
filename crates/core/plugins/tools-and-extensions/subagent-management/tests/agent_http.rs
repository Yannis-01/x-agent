//! 通过真实插件路由验证子代理定义接口的身份边界、响应形状和目录作用域。

use agent_plugin_http::RequestDirectory;
use axum::{
    Router,
    body::Body,
    extract::Request,
    http::{Method, StatusCode, header},
};
use codeagent_plugin_subagent_management::{SubagentConfig, SubagentManagementPlugin};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{Runtime, ServiceVisibility};
use core_runtime_services::http_server::{
    HttpServerService, NativeResidentClient, RequestPrincipal,
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use tower::ServiceExt;

struct Harness {
    _runtime: Runtime,
    router: Router,
    _home: tempfile::TempDir,
    user_root: PathBuf,
    workdir: PathBuf,
    project: PathBuf,
}

async fn start() -> Harness {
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

    let home = tempfile::tempdir().expect("temporary home");
    let user_root = home.path().join("user-agents");
    let workdir = home.path().join("workdir");
    let project = home.path().join("project");
    for directory in [&user_root, &workdir, &project] {
        std::fs::create_dir(directory).expect("create fixture directory");
    }

    let plugin = context
        .plugin(
            SubagentManagementPlugin,
            SubagentConfig::new(&user_root, home.path().join("unused-project-agents")),
        )
        .await
        .expect("subagent management plugin");
    plugin.ready().await.expect("subagent plugin ready");

    let router = context
        .reflect()
        .get::<HttpServerService>(ServiceVisibility::Published)
        .expect("HTTP service lookup")
        .expect("HTTP service published")
        .0
        .clone()
        .with_plugin_routes(Router::new());
    Harness {
        _runtime: runtime,
        router,
        _home: home,
        user_root,
        workdir,
        project,
    }
}

fn encode_directory(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    let mut encoded = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' | b':' => {
                encoded.push(byte as char)
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

#[allow(clippy::too_many_arguments)]
async fn send(
    router: &Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
    principal: Option<RequestPrincipal>,
    resident: bool,
    directory: &Path,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if body.is_some() {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
    }
    let mut request = match body {
        Some(value) => builder.body(Body::from(value.to_string())),
        None => builder.body(Body::empty()),
    }
    .expect("valid request");
    if let Some(principal) = principal {
        request.extensions_mut().insert(principal);
    }
    if resident {
        request.extensions_mut().insert(NativeResidentClient);
    }
    RequestDirectory::insert(
        request.extensions_mut(),
        Some(directory.to_path_buf()),
        None,
    );
    let response = router
        .clone()
        .oneshot(request)
        .await
        .expect("route answers");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read the body");
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

fn device() -> RequestPrincipal {
    RequestPrincipal::Device {
        owner_id: "local-user".to_owned(),
    }
}

#[tokio::test]
async fn agent_routes_require_a_request_principal() {
    let harness = start().await;
    let create = json!({
        "agentType": "anonymous",
        "description": "Anonymous",
        "systemPrompt": "No identity."
    });
    let update = json!({"agentType": "anonymous", "source": "userSettings"});
    let delete = json!({"agentType": "anonymous", "source": "userSettings"});
    for (method, path, body) in [
        (Method::GET, "/api/v1/agent", None),
        (Method::GET, "/api/v2/agent", None),
        (Method::GET, "/api/v2/agent/reviewer/detail", None),
        (Method::POST, "/api/v2/agent/create", Some(create)),
        (Method::POST, "/api/v2/agent/update", Some(update)),
        (Method::POST, "/api/v2/agent/delete", Some(delete)),
    ] {
        let (status, body) = send(
            &harness.router,
            method,
            path,
            body,
            None,
            false,
            &harness.workdir,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}: {body}");
        assert_eq!(body["error"]["code"], "unauthorized", "{path}");
        assert_eq!(body["error"]["error_code"], "auth.invalid_request");
        assert_eq!(
            body["error"]["message"], "Missing authentication token",
            "{path}"
        );
    }
}

#[tokio::test]
async fn launcher_and_device_principals_read_and_write_without_resident_requirement() {
    let harness = start().await;

    let (status, body) = send(
        &harness.router,
        Method::GET,
        "/api/v1/agent",
        None,
        Some(RequestPrincipal::Launcher),
        false,
        &harness.workdir,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let agents = body.as_array().expect("agent list");
    assert!(
        agents
            .iter()
            .any(|agent| agent["name"] == "general-purpose"),
        "{body}"
    );

    // 设备身份没有常驻标记也能写入：子代理定义不属于会话资源，旧处理器只要求
    // write 作用域的令牌，不要求 NativeResidentClient。
    let (status, body) = send(
        &harness.router,
        Method::POST,
        "/api/v2/agent/create",
        Some(json!({
            "agentType": "device-agent",
            "description": "Created by a device",
            "systemPrompt": "Device prompt."
        })),
        Some(device()),
        false,
        &harness.workdir,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["success"], true);
    assert_eq!(body["agentType"], "device-agent");

    let (status, body) = send(
        &harness.router,
        Method::GET,
        "/api/v1/agent",
        None,
        Some(device()),
        false,
        &harness.workdir,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body.as_array()
            .expect("agent list")
            .iter()
            .any(|agent| agent["name"] == "device-agent"),
        "{body}"
    );

    let (status, body) = send(
        &harness.router,
        Method::GET,
        "/api/v2/agent/device-agent/detail",
        None,
        Some(RequestPrincipal::Launcher),
        false,
        &harness.workdir,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["success"], true);
    assert_eq!(body["message"], "agent device-agent detail");
    assert_eq!(body["data"]["name"], "device-agent");
    assert_eq!(body["data"]["systemPrompt"], "Device prompt.");
    assert_eq!(body["data"]["source"], "userSettings");
}

#[tokio::test]
async fn list_and_detail_keep_their_response_shapes() {
    let harness = start().await;
    std::fs::write(
        harness.user_root.join("reviewer.md"),
        "---\n\
         name: reviewer\n\
         description: Reviews changes\n\
         tools: [Read, Grep]\n\
         disallowedTools: [Edit]\n\
         model: openai/gpt-5\n\
         maxTurns: 3\n\
         permissionMode: plan\n\
         memory: project\n\
         skills: [review]\n\
         color: blue\n\
         ---\n\
         Review the change.\n",
    )
    .expect("write user definition");

    let (status, body) = send(
        &harness.router,
        Method::GET,
        "/api/v1/agent",
        None,
        Some(RequestPrincipal::Launcher),
        false,
        &harness.workdir,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let reviewer = body
        .as_array()
        .expect("agent list")
        .iter()
        .find(|agent| agent["name"] == "reviewer")
        .expect("reviewer is listed")
        .clone();
    assert_eq!(reviewer["description"], "Reviews changes");
    assert_eq!(reviewer["mode"], "subagent");
    assert_eq!(reviewer["source"], "userSettings");
    assert_eq!(reviewer["tools"], json!(["Read", "Grep"]));
    assert_eq!(reviewer["skills"], json!(["review"]));
    assert_eq!(reviewer["steps"], 3.0);
    assert_eq!(reviewer["permissionMode"], "plan");
    assert_eq!(reviewer["memory"], "project");
    assert_eq!(reviewer["color"], "blue");
    assert_eq!(reviewer["model"]["providerID"], "openai");
    assert_eq!(reviewer["model"]["modelID"], "gpt-5");

    let (status, body) = send(
        &harness.router,
        Method::GET,
        "/api/v2/agent/reviewer/detail",
        None,
        Some(RequestPrincipal::Launcher),
        false,
        &harness.workdir,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["success"], true);
    assert_eq!(body["message"], "agent reviewer detail");
    let data = &body["data"];
    assert_eq!(data["name"], "reviewer");
    assert_eq!(data["systemPrompt"], "Review the change.");
    assert_eq!(data["filePath"], "reviewer.md");
    assert!(
        data["baseDir"]
            .as_str()
            .expect("base directory")
            .ends_with("user-agents")
    );
    assert_eq!(data["disallowedTools"], json!(["Edit"]));
    assert_eq!(data["resolvedTools"]["hasWildcard"], false);
    assert_eq!(data["resolvedTools"]["validTools"], json!(["Read", "Grep"]));
    assert_eq!(data["resolvedTools"]["invalidTools"], json!([]));
    assert_eq!(data["modelDisplay"], "openai/gpt-5");
}

#[tokio::test]
async fn project_scope_uses_the_request_directory() {
    let harness = start().await;
    let directory = encode_directory(&harness.project);
    let (status, body) = send(
        &harness.router,
        Method::POST,
        "/api/v2/agent/create",
        Some(json!({
            "agentType": "project-agent",
            "description": "Project scoped",
            "systemPrompt": "Project prompt.",
            "scope": "project",
            "directory": harness.project.to_string_lossy().into_owned()
        })),
        Some(RequestPrincipal::Launcher),
        false,
        &harness.workdir,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["success"], true);
    assert!(
        harness
            .project
            .join(".cac")
            .join("agents")
            .join("project-agent.md")
            .exists(),
        "the definition must be written under the requested project directory"
    );

    let (status, body) = send(
        &harness.router,
        Method::GET,
        &format!("/api/v1/agent?directory={directory}"),
        None,
        Some(RequestPrincipal::Launcher),
        false,
        &harness.workdir,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body.as_array()
            .expect("agent list")
            .iter()
            .any(|agent| agent["name"] == "project-agent"),
        "{body}"
    );

    let (status, body) = send(
        &harness.router,
        Method::GET,
        "/api/v1/agent",
        None,
        Some(RequestPrincipal::Launcher),
        false,
        &harness.workdir,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body.as_array()
            .expect("agent list")
            .iter()
            .all(|agent| agent["name"] != "project-agent"),
        "the default working directory must not see the other project: {body}"
    );

    let (status, body) = send(
        &harness.router,
        Method::GET,
        &format!("/api/v2/agent/project-agent/detail?directory={directory}"),
        None,
        Some(RequestPrincipal::Launcher),
        false,
        &harness.workdir,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["name"], "project-agent");
    assert_eq!(body["data"]["source"], "projectSettings");

    // 只给出 workspace 时无法解析目录，保持 400 validation。
    let (status, body) = send(
        &harness.router,
        Method::GET,
        "/api/v1/agent?workspace=ws_1",
        None,
        Some(RequestPrincipal::Launcher),
        false,
        &harness.workdir,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "invalid_request");
    assert!(
        body["error"]["message"]
            .as_str()
            .expect("detail")
            .contains("workspace cannot be resolved")
    );
}

#[tokio::test]
async fn write_routes_keep_scope_conflict_and_not_found_semantics() {
    let harness = start().await;

    for scope in ["local", "additional"] {
        let (status, body) = send(
            &harness.router,
            Method::POST,
            "/api/v2/agent/create",
            Some(json!({
                "agentType": "scoped",
                "description": "Scoped",
                "systemPrompt": "Scoped prompt.",
                "scope": scope
            })),
            Some(RequestPrincipal::Launcher),
            false,
            &harness.workdir,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{scope}: {body}");
        assert_eq!(body["error"]["code"], "invalid_request", "{scope}");
    }

    let (status, body) = send(
        &harness.router,
        Method::POST,
        "/api/v2/agent/create",
        Some(json!({
            "agentType": "Invalid Name",
            "description": "Invalid",
            "systemPrompt": "Invalid prompt."
        })),
        Some(RequestPrincipal::Launcher),
        false,
        &harness.workdir,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "invalid_request");

    let (status, body) = send(
        &harness.router,
        Method::POST,
        "/api/v2/agent/create",
        Some(json!({"unexpected": true})),
        Some(RequestPrincipal::Launcher),
        false,
        &harness.workdir,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "invalid_request");

    let create = json!({
        "agentType": "lifecycle",
        "description": "Before",
        "systemPrompt": "Before prompt."
    });
    let (status, body) = send(
        &harness.router,
        Method::POST,
        "/api/v2/agent/create",
        Some(create.clone()),
        Some(RequestPrincipal::Launcher),
        false,
        &harness.workdir,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = send(
        &harness.router,
        Method::POST,
        "/api/v2/agent/create",
        Some(create),
        Some(RequestPrincipal::Launcher),
        false,
        &harness.workdir,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "conflict");

    let (status, body) = send(
        &harness.router,
        Method::POST,
        "/api/v2/agent/update",
        Some(json!({
            "agentType": "lifecycle",
            "source": "userSettings",
            "description": "After"
        })),
        Some(RequestPrincipal::Launcher),
        false,
        &harness.workdir,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["success"], true);
    assert_eq!(body["agentType"], "lifecycle");

    let (status, body) = send(
        &harness.router,
        Method::POST,
        "/api/v2/agent/delete",
        None,
        Some(RequestPrincipal::Launcher),
        false,
        &harness.workdir,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "invalid_request");

    let (status, body) = send(
        &harness.router,
        Method::POST,
        "/api/v2/agent/delete?workspace=ws_1",
        Some(json!({"agentType": "lifecycle", "source": "projectSettings"})),
        Some(RequestPrincipal::Launcher),
        false,
        &harness.workdir,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "invalid_request");

    let (status, body) = send(
        &harness.router,
        Method::POST,
        "/api/v2/agent/delete",
        Some(json!({"agentType": "lifecycle", "source": "userSettings"})),
        Some(RequestPrincipal::Launcher),
        false,
        &harness.workdir,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["success"], true);
    assert_eq!(body["agentType"], "lifecycle");
    assert_eq!(body["source"], "userSettings");
    assert_eq!(body["scope"], "user");
    assert_eq!(body["fileDeleted"], true);
    assert_eq!(body["disabledWritten"], false);

    let (status, body) = send(
        &harness.router,
        Method::GET,
        "/api/v2/agent/crud014-ghost-e2e/detail",
        None,
        Some(RequestPrincipal::Launcher),
        false,
        &harness.workdir,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], "not_found");
    assert_eq!(body["error"]["error_code"], "agent.not_found");
    assert_eq!(
        body["error"]["message"],
        r#"Agent "crud014-ghost-e2e" not found"#
    );

    let (status, body) = send(
        &harness.router,
        Method::POST,
        "/api/v2/agent/delete",
        Some(json!({"agentType": "lifecycle", "source": "userSettings"})),
        Some(RequestPrincipal::Launcher),
        false,
        &harness.workdir,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], "not_found");
    assert_eq!(body["error"]["error_code"], "agent.not_found");
}
