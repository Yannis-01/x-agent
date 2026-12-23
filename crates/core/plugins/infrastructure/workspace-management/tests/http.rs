//! `/workspaces` 的 HTTP 接口：契约 `workspaces.create`、`workspaces.list` 与 `workspaces.get`
//! 在 V1、V2 路径上的请求、响应与错误信封。

mod support;

use core_runtime_services::http_server::RequestPrincipal;
use serde_json::{Value, json};
use std::sync::Arc;
use support::{FakeSessions, Harness};
use tower::ServiceExt;

async fn send(
    harness: &Harness,
    method: axum::http::Method,
    uri: &str,
    body: Option<Value>,
) -> (axum::http::StatusCode, Value) {
    let request = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header(axum::http::header::CONTENT_TYPE, "application/json");
    let mut request = match body {
        Some(value) => request.body(axum::body::Body::from(value.to_string())),
        None => request.body(axum::body::Body::empty()),
    }
    .expect("valid request");
    request.extensions_mut().insert(RequestPrincipal::Launcher);
    let response = harness
        .router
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

/// SDV for the workspace HTTP contract.
/// # Brief
/// Create, list and read workspaces over both API versions and verify the contract payloads.
#[tokio::test]
async fn workspaces_are_created_listed_and_read_over_http() {
    let harness = support::start().await;
    let _activation = harness.mount(Arc::new(FakeSessions::default())).await;
    let first = support::directory(&harness, "first");
    let second = support::directory(&harness, "second");
    let first_text = first.to_string_lossy().into_owned();

    for prefix in ["/api/v1", "/api/v2"] {
        let (status, body) = send(
            &harness,
            axum::http::Method::POST,
            &format!("{prefix}/workspaces"),
            Some(json!({ "cwd": first_text, "additional_roots": ["/extra"], "env": { "KEY": "value" }, "permission_policy": { "mode": "plan" } })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        assert_eq!(body["id"], "ws_1");
        assert_eq!(body["cwd"], first_text);
        assert_eq!(body["directory"], first_text);
        assert_eq!(body["additional_roots"], json!(["/extra"]));
        assert_eq!(body["env"], json!({ "KEY": "value" }));
        assert_eq!(body["permission_policy"], json!({ "mode": "plan" }));
        assert!(body["created_at"].as_str().unwrap().ends_with('Z'));
    }
    // 目录已登记时返回已有记录，随附属性不被覆盖。
    let (status, body) = send(
        &harness,
        axum::http::Method::POST,
        "/api/v2/workspaces",
        Some(json!({ "cwd": first_text, "env": { "KEY": "changed" } })),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(body["env"], json!({ "KEY": "value" }));

    let (_, body) = send(
        &harness,
        axum::http::Method::POST,
        "/api/v2/workspaces",
        Some(json!({ "cwd": second.to_string_lossy() })),
    )
    .await;
    assert_eq!(body["id"], "ws_2");
    assert!(body.get("permission_policy").is_none());

    let (status, body) = send(
        &harness,
        axum::http::Method::GET,
        "/api/v1/workspaces",
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(body["data"].as_array().expect("page").len(), 2);
    assert!(body["next_cursor"].is_null());

    // 分页：游标是过滤后列表的整数偏移量。
    let (_, page) = send(
        &harness,
        axum::http::Method::GET,
        "/api/v2/workspaces?limit=1",
        None,
    )
    .await;
    assert_eq!(page["data"][0]["id"], "ws_1");
    assert_eq!(page["next_cursor"], "1");
    let (_, page) = send(
        &harness,
        axum::http::Method::GET,
        "/api/v2/workspaces?limit=1&cursor=1",
        None,
    )
    .await;
    assert_eq!(page["data"][0]["id"], "ws_2");
    assert!(page["next_cursor"].is_null());

    // 空串游标与缺省等价；越界游标返回空页。
    let (_, page) = send(
        &harness,
        axum::http::Method::GET,
        "/api/v2/workspaces?limit=1&cursor=",
        None,
    )
    .await;
    assert_eq!(page["data"][0]["id"], "ws_1");
    let (status, page) = send(
        &harness,
        axum::http::Method::GET,
        "/api/v2/workspaces?cursor=999",
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "{page}");
    assert_eq!(page["data"], json!([]));
    assert!(page["next_cursor"].is_null());

    // 按 cwd 过滤。
    let (_, page) = send(
        &harness,
        axum::http::Method::GET,
        &format!("/api/v2/workspaces?cwd={}", second.to_string_lossy()),
        None,
    )
    .await;
    assert_eq!(page["data"].as_array().expect("page").len(), 1);
    assert_eq!(page["data"][0]["id"], "ws_2");

    let (status, body) = send(
        &harness,
        axum::http::Method::GET,
        "/api/v2/workspaces/ws_1",
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(body["id"], "ws_1");
}

/// SDV for workspace HTTP errors.
/// # Brief
/// Send invalid directories, identifiers and paging parameters; each yields the documented error.
#[tokio::test]
async fn invalid_workspace_requests_yield_the_error_envelope() {
    let harness = support::start().await;
    let _activation = harness.mount(Arc::new(FakeSessions::default())).await;
    let file = harness.data.path().join("file.txt");
    std::fs::write(&file, "content").expect("write file");

    for cwd in [
        file.to_string_lossy().into_owned(),
        harness
            .data
            .path()
            .join("missing")
            .to_string_lossy()
            .into_owned(),
    ] {
        let (status, body) = send(
            &harness,
            axum::http::Method::POST,
            "/api/v2/workspaces",
            Some(json!({ "cwd": cwd })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["error_code"], "workspace.invalid_directory");
        assert_eq!(
            body["error"]["details"]["validation_errors"][0]["path"][0],
            "cwd"
        );
    }

    let (status, body) = send(
        &harness,
        axum::http::Method::GET,
        "/api/v2/workspaces/ws_9",
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["error_code"], "workspace.not_found");
    assert_eq!(body["error"]["code"], "not_found");

    let (status, body) = send(
        &harness,
        axum::http::Method::GET,
        "/api/v2/workspaces/not-an-id",
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["error_code"], "workspace.not_found");
    assert_eq!(body["error"]["code"], "not_found");

    // WORKSPACES-014 所用的不存在标识：格式同样不合法，仍应按不存在处理。
    let (status, body) = send(
        &harness,
        axum::http::Method::GET,
        "/api/v1/workspaces/ws-smoke-nonexistent-0000",
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["error_code"], "workspace.not_found");
    assert_eq!(body["error"]["code"], "not_found");
    let message = body["error"]["message"].as_str().expect("message");
    assert!(message.contains("not found"), "{message}");
    assert!(!body.to_string().contains("ws-smoke-nonexistent-0000"));

    for query in ["limit=0", "limit=-1", "limit=1.5", "limit=abc"] {
        let (status, body) = send(
            &harness,
            axum::http::Method::GET,
            &format!("/api/v1/workspaces?{query}"),
            None,
        )
        .await;
        assert_eq!(
            status,
            axum::http::StatusCode::BAD_REQUEST,
            "{query}: {body}"
        );
        assert_eq!(body["error"]["error_code"], "workspace.invalid_request");
    }

    // 上限按规格固定为 1000；超出时返回独立的错误码。
    for query in ["limit=1001", "limit=9007199254740991"] {
        let (status, body) = send(
            &harness,
            axum::http::Method::GET,
            &format!("/api/v1/workspaces?{query}"),
            None,
        )
        .await;
        assert_eq!(
            status,
            axum::http::StatusCode::BAD_REQUEST,
            "{query}: {body}"
        );
        assert_eq!(body["error"]["error_code"], "workspace.limit_invalid");
        assert!(body.get("data").is_none());
        let text = body.to_string();
        assert!(text.contains("limit"), "{text}");
    }
    let (status, body) = send(
        &harness,
        axum::http::Method::GET,
        "/api/v1/workspaces?limit=1000",
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");

    // 游标必须是偏移量；无法解析的游标返回错误而不是空页。
    let (status, body) = send(
        &harness,
        axum::http::Method::GET,
        "/api/v1/workspaces?cursor=invalid-cursor-smoke-0000",
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["error_code"], "workspace.cursor_invalid");
    let text = body.to_string();
    assert!(
        text.contains("cursor") && text.contains("invalid"),
        "{text}"
    );
    assert!(body.get("data").is_none());
}

/// 在数据目录下布置一个带安全风险的项目，返回项目内的一个子目录。
fn risky_project(harness: &Harness, name: &str) -> std::path::PathBuf {
    let root = harness.data.path().join(name);
    for directory in [".git", ".cac/commands", ".cac/skills/skill", "nested"] {
        std::fs::create_dir_all(root.join(directory)).expect("create directory");
    }
    std::fs::write(
        root.join(".cac/settings.json"),
        json!({
            "hooks": {"PreToolUse": [{"hooks": [{"type": "command", "command": "echo hook"}]}]},
            "permissions": {
                "allow": ["Bash(npm run *)", "Read"],
                "defaultMode": "default",
                "additionalDirectories": ["/extra"]
            },
            "env": {"MY_TOKEN": "secret-value", "BASH_MAX_TIMEOUT_MS": "600000"},
            "apiKeyHelper": "/bin/helper"
        })
        .to_string(),
    )
    .expect("write settings");
    std::fs::write(
        root.join(".mcp.json"),
        json!({"mcpServers": {"docs": {"command": "npx", "args": ["-y", "docs"]}}}).to_string(),
    )
    .expect("write mcp config");
    std::fs::write(root.join(".cac/commands/deploy.md"), "run").expect("write command");
    std::fs::write(root.join(".cac/skills/skill/SKILL.md"), "skill").expect("write skill");
    root.join("nested")
}

/// 信任状态文件使用的目录键：解析后的真实路径，分隔符统一为 `/`。
fn trust_key(directory: &std::path::Path) -> String {
    // Windows 的规范路径带 `\\?\` 前缀，存储时不使用它。
    let canonical = std::fs::canonicalize(directory)
        .expect("canonical directory")
        .to_string_lossy()
        .into_owned();
    canonical
        .strip_prefix(r"\\?\")
        .unwrap_or(&canonical)
        .replace('\\', "/")
}

fn risk<'a>(body: &'a Value, key: &str) -> &'a Value {
    body["risks"]
        .as_array()
        .expect("risks")
        .iter()
        .find(|risk| risk["key"] == key)
        .unwrap_or_else(|| panic!("risk {key} is always reported"))
}

/// SDV for workspace trust by directory.
/// # Brief
/// Query trust for a directory inside a Git repository, verify the risk list, then set and clear
/// trust and confirm the saved state and its side effects.
#[tokio::test]
async fn trust_by_directory_reports_risks_and_persists_consent() {
    let harness = support::start_with_global_state(Some(json!({
        "theme": "dark",
        "projects": {"other": {"providers": {"x": {}}}}
    })))
    .await;
    let _activation = harness.mount(Arc::new(FakeSessions::default())).await;
    let child = risky_project(&harness, "project");
    let project = harness.data.path().join("project");
    let key = trust_key(&project);
    let state_file = harness.data.path().join(".cac.json");
    let query = format!(
        "/api/v2/workspaces/trust?directory={}",
        child.to_string_lossy()
    );

    let (status, body) = send(&harness, axum::http::Method::GET, &query, None).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(body["trusted"], false);
    // 信任范围是 Git 仓库根目录，返回的是它规范化后的键。
    assert_eq!(body["directory"], key);
    assert_eq!(body["risks"].as_array().unwrap().len(), 16);
    assert_eq!(risk(&body, "hooks")["detected"], true);
    assert_eq!(
        risk(&body, "hooks")["items"][0]["description"],
        "Hook [PreToolUse] (command): command=\"echo hook\""
    );
    assert_eq!(
        risk(&body, "bash_permissions")["items"][0]["description"],
        "Bash(npm run *)"
    );
    assert_eq!(
        risk(&body, "permission_non_bash_allow")["items"][0]["description"],
        "Read"
    );
    assert_eq!(
        risk(&body, "dangerous_env_vars")["items"][0]["description"],
        "MY_TOKEN=secret-value"
    );
    assert_eq!(
        risk(&body, "dangerous_env_vars")["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        risk(&body, "mcp_servers")["items"][0]["description"],
        "docs: stdio npx -y docs"
    );
    assert_eq!(
        risk(&body, "api_key_helper")["items"][0]["description"],
        "/bin/helper"
    );
    assert_eq!(
        risk(&body, "permission_additional_dirs")["items"][0]["description"],
        "/extra"
    );
    assert_eq!(risk(&body, "cac_commands")["detected"], true);
    assert_eq!(risk(&body, "cac_skills")["detected"], true);
    assert_eq!(risk(&body, "permission_default_mode")["detected"], false);
    assert_eq!(risk(&body, "permission_default_mode")["sources"], json!([]));
    assert_eq!(risk(&body, "enable_all_project_mcp")["detected"], false);
    assert_eq!(
        risk(&body, "hooks")["sources"][0],
        root_file(&project, ".cac/settings.json")
    );
    // 查询不写入任何状态：预置文件的内容保持原样。
    let before: Value =
        serde_json::from_slice(&std::fs::read(&state_file).expect("read state")).unwrap();
    assert_eq!(before["theme"], "dark");
    let (status, body) = send(
        &harness,
        axum::http::Method::POST,
        "/api/v2/workspaces/trust",
        Some(json!({"directory": child.to_string_lossy(), "trusted": true})),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(body["trusted"], true);
    assert_eq!(body["directory"], key);
    assert_eq!(body["risks"], json!([]));
    let saved: Value =
        serde_json::from_slice(&std::fs::read(&state_file).expect("read state")).unwrap();
    assert_eq!(saved["projects"][&key]["hasTrustDialogAccepted"], true);
    assert_eq!(saved["theme"], "dark");
    assert_eq!(saved["projects"]["other"]["providers"]["x"], json!({}));

    // 信任仓库根目录后，子目录随之可信。
    let (status, body) = send(&harness, axum::http::Method::GET, &query, None).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(body["trusted"], true);

    // 取消信任。
    let (_, body) = send(
        &harness,
        axum::http::Method::POST,
        "/api/v2/workspaces/trust",
        Some(json!({"directory": project.to_string_lossy(), "trusted": false})),
    )
    .await;
    assert_eq!(body["trusted"], false);
    let (_, body) = send(&harness, axum::http::Method::GET, &query, None).await;
    assert_eq!(body["trusted"], false);

    // 目录不存在时拒绝；信任接口只在 V2 路径上提供。
    let (status, body) = send(
        &harness,
        axum::http::Method::GET,
        &format!(
            "/api/v2/workspaces/trust?directory={}",
            harness.data.path().join("missing").to_string_lossy()
        ),
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["error_code"], "workspace.invalid_directory");
    let (status, _) = send(
        &harness,
        axum::http::Method::GET,
        "/api/v1/workspaces/trust",
        None,
    )
    .await;
    // V1 没有信任接口：这个路径按“标识为 trust 的 Workspace”处理，返回不存在。
    assert_eq!(status, axum::http::StatusCode::NOT_FOUND);
}

fn root_file(root: &std::path::Path, relative: &str) -> String {
    let canonical = std::fs::canonicalize(root.join(relative))
        .expect("project file")
        .to_string_lossy()
        .into_owned();
    canonical
        .strip_prefix(r"\\?\")
        .unwrap_or(&canonical)
        .to_owned()
}

/// SDV for workspace trust by workspace id.
/// # Brief
/// Register a project as a workspace, then query and set trust through its workspace id.
#[tokio::test]
async fn trust_by_workspace_id_uses_the_registered_directory() {
    let harness = support::start().await;
    let _activation = harness.mount(Arc::new(FakeSessions::default())).await;
    let child = risky_project(&harness, "project");
    let project = harness.data.path().join("project");
    let (status, body) = send(
        &harness,
        axum::http::Method::POST,
        "/api/v2/workspaces",
        Some(json!({"cwd": child.to_string_lossy()})),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");

    let (status, body) = send(
        &harness,
        axum::http::Method::GET,
        "/api/v2/workspaces/ws_1/trust",
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(body["trusted"], false);
    assert_eq!(body["directory"], trust_key(&project));
    assert_eq!(body["risks"].as_array().unwrap().len(), 16);

    let (status, body) = send(
        &harness,
        axum::http::Method::POST,
        "/api/v2/workspaces/ws_1/trust",
        Some(json!({"trusted": true})),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(body["trusted"], true);
    assert_eq!(body["risks"], json!([]));

    let (status, body) = send(
        &harness,
        axum::http::Method::GET,
        "/api/v2/workspaces/ws_9/trust",
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["error_code"], "workspace.not_found");
}
