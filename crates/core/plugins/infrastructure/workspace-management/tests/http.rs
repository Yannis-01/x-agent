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

    // 分页：游标是上一页最后一条的标识。
    let (_, page) = send(
        &harness,
        axum::http::Method::GET,
        "/api/v2/workspaces?limit=1",
        None,
    )
    .await;
    assert_eq!(page["data"][0]["id"], "ws_1");
    assert_eq!(page["next_cursor"], "ws_1");
    let (_, page) = send(
        &harness,
        axum::http::Method::GET,
        "/api/v2/workspaces?limit=1&cursor=ws_1",
        None,
    )
    .await;
    assert_eq!(page["data"][0]["id"], "ws_2");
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
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["error_code"], "workspace.invalid_request");

    for query in ["limit=0", "limit=-1", "limit=abc"] {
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

    // 契约只要求 limit 是正整数：超过一页常用大小的取值同样被接受。
    let directory = support::directory(&harness, "accepted");
    let (status, body) = send(
        &harness,
        axum::http::Method::POST,
        "/api/v2/workspaces",
        Some(json!({ "cwd": directory.to_string_lossy() })),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    let (status, body) = send(
        &harness,
        axum::http::Method::GET,
        "/api/v2/workspaces?limit=9007199254740991",
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(body["data"].as_array().expect("page").len(), 1);

    // 契约没有规定游标的格式：无法识别的游标返回空页，而不是报错。
    let (status, body) = send(
        &harness,
        axum::http::Method::GET,
        "/api/v1/workspaces?cursor=bogus",
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(body["data"], json!([]));
    assert!(body["next_cursor"].is_null());
}
