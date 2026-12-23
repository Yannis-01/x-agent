//! 通过真实插件路由验证技能接口的身份边界、v1/v2 响应形状和写操作结果。

use agent_plugin_http::RequestDirectory;
use axum::{Router, body::Body, extract::Request, http::StatusCode, response::Response};
use codeagent_plugin_skill_management::{SkillConfig, SkillPlugin};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{FiberState, Runtime, ServiceVisibility};
use core_runtime_services::http_server::{HttpServerService, RequestPrincipal};
use serde_json::{Value, json};
use std::path::Path;
use tempfile::TempDir;
use tower::ServiceExt;

fn write_skill(root: &Path, name: &str, body: &str) {
    let directory = root.join(name);
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {name} description\n---\n{body}\n"),
    )
    .unwrap();
}

async fn start() -> (Runtime, Router, TempDir, TempDir) {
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

    let user = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let skill = context
        .plugin(SkillPlugin, SkillConfig::new(user.path(), project.path()))
        .await
        .expect("skill plugin");
    skill.ready().await.expect("skill plugin ready");
    assert_eq!(skill.state().state, FiberState::Active);

    let router = context
        .reflect()
        .get::<HttpServerService>(ServiceVisibility::Published)
        .expect("HTTP service lookup")
        .expect("HTTP service published")
        .0
        .clone()
        .with_plugin_routes(Router::new());
    (runtime, router, user, project)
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
async fn skill_toggle_reports_missing_id_on_both_versions() {
    let (_runtime, router, _user, _project) = start().await;
    for version in ["v1", "v2"] {
        for action in ["enable", "disable"] {
            let path = format!("/api/{version}/skill/{action}");
            let (status, body) = call(
                &router,
                "POST",
                &path,
                Some(RequestPrincipal::Launcher),
                Some("{}"),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {body}");
            assert_eq!(body["error"]["code"], "invalid_request", "{path}: {body}");
            let issue = &body["error"]["details"]["validation_errors"][0];
            assert_eq!(issue["path"], json!(["id"]), "{path}: {body}");
            assert_eq!(issue["message"], "Required", "{path}: {body}");
        }
    }
}

#[tokio::test]
async fn skill_list_requires_a_principal_on_both_versions() {
    let (_runtime, router, user, _project) = start().await;
    write_skill(user.path(), "safe-edit", "Edit with care.");

    for path in ["/api/v1/skill", "/api/v2/skill"] {
        let (status, body) = call(&router, "GET", path, None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}: {body}");
        assert_eq!(body["error"]["code"], "unauthorized");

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
        assert_eq!(body[0]["name"], "safe-edit");
        assert_eq!(body[0]["skillState"], "on");
    }
}

#[tokio::test]
async fn skill_detail_preserves_directory_and_missing_id() {
    let (_runtime, router, user, _project) = start().await;
    write_skill(user.path(), "demo", "demo content");
    let mut missing = None;
    for query in [
        "directory=.",
        "id=&directory=.",
        "id=demo&directory=.&extra=x",
        "id=demo&id=other",
        "id=demo&directory=a&directory=b",
    ] {
        let (status, body) = call(
            &router,
            "GET",
            &format!("/api/v1/skill/detail?{query}"),
            Some(RequestPrincipal::Launcher),
            None,
        )
        .await;
        match query {
            "directory=." => {
                assert!(status.is_client_error());
                missing = Some((status, body));
            }
            "id=&directory=." => assert_eq!(Some((status, body)), missing),
            "id=demo&directory=.&extra=x" => {
                assert_eq!(status, StatusCode::OK, "{body}");
                assert_eq!(body["info"]["name"], "demo");
            }
            _ => assert_eq!(status, StatusCode::BAD_REQUEST),
        }
    }
}

#[tokio::test]
async fn skill_detail_keeps_the_v1_and_v2_shapes() {
    let (_runtime, router, user, _project) = start().await;
    write_skill(user.path(), "deep", &"line\n".repeat(120));

    let (status, detail) = call(
        &router,
        "GET",
        "/api/v1/skill/detail?id=deep",
        Some(RequestPrincipal::Launcher),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["truncated"], true);
    assert_eq!(detail["original_lines"], 120);
    assert_eq!(detail["content"].as_str().unwrap().lines().count(), 80);
    assert_eq!(detail["info"]["name"], "deep");

    let (status, detail) = call(
        &router,
        "GET",
        "/api/v2/skill/deep",
        Some(RequestPrincipal::Launcher),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["success"], true);
    assert_eq!(detail["data"]["id"], "deep");
    assert_eq!(detail["data"]["scope"], "user");
    assert_eq!(detail["data"]["truncated"], true);
    assert_eq!(
        detail["data"]["content"].as_str().unwrap().lines().count(),
        80
    );

    let (status, body) = call(
        &router,
        "GET",
        "/api/v2/skill/missing",
        Some(RequestPrincipal::Launcher),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], "not_found");
}

#[tokio::test]
async fn skill_writes_accept_an_authenticated_principal_and_persist() {
    let (_runtime, router, user, _project) = start().await;
    write_skill(user.path(), "safe-edit", "Edit with care.");

    let (status, body) = call(
        &router,
        "POST",
        "/api/v1/skill/disable",
        Some(RequestPrincipal::Device {
            owner_id: "local-user".to_owned(),
        }),
        Some(r#"{"id":"safe-edit"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({"success": true, "message": "skill safe-edit disabled"})
    );

    let (_, list) = call(
        &router,
        "GET",
        "/api/v2/skill",
        Some(RequestPrincipal::Launcher),
        None,
    )
    .await;
    assert_eq!(list[0]["enabled"], false);
    assert_eq!(list[0]["skillState"], "off");

    let (status, body) = call(
        &router,
        "POST",
        "/api/v1/skill/enable",
        None,
        Some(r#"{"id":"safe-edit"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["error"]["code"], "unauthorized");
}

#[tokio::test]
async fn skill_delete_removes_the_asset_and_reports_a_second_delete_as_not_found() {
    let (_runtime, router, user, _project) = start().await;
    write_skill(user.path(), "safe-edit", "Edit with care.");

    let (status, body) = call(
        &router,
        "DELETE",
        "/api/v2/skill",
        Some(RequestPrincipal::Launcher),
        Some(r#"{"id":"safe-edit"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["success"], true);
    assert!(!user.path().join("safe-edit").exists());

    // 重复删除：技能已经不存在，回答 200 和 `success: false`（问题 #85）。
    let (status, body) = call(
        &router,
        "DELETE",
        "/api/v2/skill",
        Some(RequestPrincipal::Launcher),
        Some(r#"{"id":"safe-edit"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["success"], false, "{body}");
    assert!(
        body["message"].as_str().unwrap().contains("not found"),
        "{body}"
    );
}

/// 问题 #85：对不存在的技能启用、禁用、删除时，回答 200 和 `success: false`，
/// 说明文字里带有 `not found`，不用 404。v1 和 v2 相同。
#[tokio::test]
async fn skill_enable_disable_and_remove_report_a_missing_skill_as_success_false() {
    let (_runtime, router, _user, _project) = start().await;
    for version in ["v1", "v2"] {
        for (method, path) in [
            ("POST", "skill/disable"),
            ("POST", "skill/enable"),
            ("DELETE", "skill"),
        ] {
            let (status, body) = call(
                &router,
                method,
                &format!("/api/{version}/{path}"),
                Some(RequestPrincipal::Launcher),
                Some(r#"{"id":"ghost-skill-not-exist"}"#),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::OK,
                "{method} /api/{version}/{path}: {body}"
            );
            assert_eq!(
                body["success"], false,
                "{method} /api/{version}/{path}: {body}"
            );
            assert!(
                body["message"].as_str().unwrap().contains("not found"),
                "{method} /api/{version}/{path}: {body}"
            );
        }
    }
}

#[tokio::test]
async fn skill_exists_respects_scope_and_preserves_missing_id_errors() {
    let (_runtime, router, user, _project) = start().await;
    write_skill(user.path(), "safe-edit", "Edit with care.");
    for version in ["v1", "v2"] {
        let path = format!("/api/{version}/skill/exists");
        for (query, expected) in [
            ("id=safe-edit", true),
            (
                "id=safe-edit&isProject=false&directory=.&workspace=test",
                true,
            ),
            ("id=safe-edit&isProject=true", false),
        ] {
            let (status, body) = call(
                &router,
                "GET",
                &format!("{path}?{query}"),
                Some(RequestPrincipal::Launcher),
                None,
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body["data"]["isExist"], expected);
        }
        let mut errors = Vec::new();
        for query in ["isProject=true", "id=%20"] {
            let (status, body) = call(
                &router,
                "GET",
                &format!("{path}?{query}"),
                Some(RequestPrincipal::Launcher),
                None,
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            errors.push(body["error"].clone());
        }
        assert_eq!(errors[0], errors[1]);
        let (status, _) = call(&router, "GET", &path, None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
}

#[tokio::test]
async fn blank_skill_inputs_are_rejected_before_catalog_lookup() {
    let (_runtime, router, _user, _project) = start().await;
    for version in ["v1", "v2"] {
        for (method, suffix, body, field) in [
            ("GET", "/exists", None, "id"),
            ("POST", "/enable", Some(r#"{"id":""}"#), "id"),
            ("POST", "/disable", Some(r#"{"id":" "}"#), "id"),
            ("DELETE", "", Some(r#"{"id":""}"#), "id"),
            ("POST", "/validate", Some(r#"{"filePath":""}"#), "filePath"),
        ] {
            let path = format!("/api/{version}/skill{suffix}");
            let (status, body) = call(
                &router,
                method,
                &path,
                Some(RequestPrincipal::Launcher),
                body,
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {body}");
            assert_eq!(
                body["error"]["details"]["validation_errors"][0]["path"],
                json!([field])
            );
        }
    }
}

#[tokio::test]
async fn skill_write_receipts_match_on_both_versions() {
    for version in ["v1", "v2"] {
        let (_runtime, router, user, _project) = start().await;
        write_skill(user.path(), "safe-edit", "Edit with care.");
        for (method, suffix, message) in [
            ("POST", "/disable", "skill safe-edit disabled"),
            ("POST", "/enable", "skill safe-edit set to on"),
            ("DELETE", "", "skill safe-edit removed"),
        ] {
            let path = format!("/api/{version}/skill{suffix}");
            let (status, body) = call(
                &router,
                method,
                &path,
                Some(RequestPrincipal::Launcher),
                Some(r#"{"id":"safe-edit"}"#),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{path}: {body}");
            assert_eq!(body, json!({"success":true,"message":message}), "{path}");
        }
    }
}
