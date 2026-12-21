//! `session-export` 的 HTTP 端点黑盒测试：真实运行时里挂载真实插件栈（transcript + JSONL 后端 +
//! session-meta + session + session-export）与记录路由的假 HTTP 服务，只经路由发请求。
//!
//! 覆盖端点注册（仅 v2）、成功响应的字段与落盘文件、文件名与输出目录的指定，以及错误映射
//! （参数非法 400、会话不存在或无消息 404、文件已存在 409、未知字段 4xx）。

use crate::support;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use agent_plugin_http::Method;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use codeagent_plugin_session_management::ContextServiceSnapshot;
use codeagent_plugin_session_management::codeagent::session_meta::SessionMetaConfig;
use codeagent_plugin_session_management::codeagent::transcript::Transcript;
use codeagent_plugin_session_management::codeagent::transcript_jsonl::{
    JsonlStore, JsonlStoreConfig, SharedJsonlStore,
};
use codeagent_plugin_session_management::plugin::codeagent::session::SessionPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_export::SessionExportPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_meta::SessionMetaPlugin;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::session::CreateSessionParams;
use context_management_contracts::transcript::service::TranscriptService;
use cordis_plugin_sdk::{Context, FiberHandle, Runtime};
use core_contracts::SessionId;
use http_body_util::BodyExt;
use tower::ServiceExt;

/// 导出端点按设计只在 v2 提供。
const ROUTE: &str = "/api/v2/session/{session_id}/export";

/// 已挂载的插件栈；运行时与插件 fiber 必须活到测试结束，否则插件会被卸载。
struct Stack {
    _runtime: Runtime,
    _fibers: Vec<FiberHandle>,
    root: Context,
    /// 会话的工作目录，也是导出文件的缺省输出目录。
    work: PathBuf,
}

/// 挂载真实插件栈与记录路由的假 HTTP 服务；返回栈与记录下来的路由表。
async fn mount(root_dir: &Path) -> (Stack, support::http::RecordedRoutes) {
    let (runtime, root) = support::runtime();
    let routes = support::http::RecordedRoutes::default();
    let work = root_dir.join("work");
    std::fs::create_dir(&work).unwrap();
    let mut fibers = Vec::new();
    fibers.push(
        root.plugin(
            support::http::FakeHttpPlugin {
                routes: routes.clone(),
            },
            (),
        )
        .await
        .unwrap(),
    );
    fibers.push(root.plugin(Transcript::new(), ()).await.unwrap());
    let store = Arc::new(JsonlStore::with_test_write_settings(
        JsonlStoreConfig::new(root_dir.join("home")),
        Duration::ZERO,
        100_usize * 1024_usize * 1024_usize,
    ));
    let shared = SharedJsonlStore::new(Arc::clone(&store));
    let transcript = root.service_snapshot::<TranscriptService>().unwrap();
    transcript
        .api
        .register_store(Box::new(shared.clone()))
        .expect("a fresh transcript accepts its first backend");
    fibers.push(
        root.plugin(
            SessionMetaPlugin,
            SessionMetaConfig {
                db_path: Some(root_dir.join("session_meta.db")),
                ..Default::default()
            },
        )
        .await
        .unwrap(),
    );
    fibers.push(
        root.plugin(SessionPlugin, support::test_config(root_dir))
            .await
            .unwrap(),
    );
    fibers.push(root.plugin(SessionExportPlugin, ()).await.unwrap());
    assert!(
        support::http::wait_for_routes(&routes, 9_usize).await,
        "会话端点 8 个与导出端点 1 个都应注册完"
    );
    (
        Stack {
            _runtime: runtime,
            _fibers: fibers,
            root,
            work,
        },
        routes,
    )
}

/// 创建工作目录为 `work` 的会话并追加 user 消息（消息 ID 与文本相同）。
async fn seed_session(stack: &Stack, session_id: &str, messages: &[&str]) -> SessionId {
    let sessions = stack.root.service_snapshot::<SessionService>().unwrap();
    let sid = SessionId::from(session_id.to_owned());
    sessions
        .api
        .create_session(CreateSessionParams {
            session_id: Some(sid.clone()),
            cwd: Some(stack.work.clone()),
            ..CreateSessionParams::default()
        })
        .await
        .unwrap();
    for text in messages {
        sessions
            .api
            .append_message(&sid, support::user_message(text, text), None)
            .await
            .unwrap();
    }
    sid
}

/// 发一次导出请求：`query` 直接拼在路径后（可为空），`body` 是 JSON 请求体。
async fn post_export(
    routes: &support::http::RecordedRoutes,
    session_id: &str,
    query: &str,
    body: &str,
) -> (StatusCode, serde_json::Value) {
    let router = routes
        .router(Method::POST, ROUTE)
        .expect("导出路由必须按契约路径注册");
    let request = Request::builder()
        .method(axum::http::Method::POST)
        .uri(format!("/api/v2/session/{session_id}/export{query}"))
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, value)
}

/// 错误信封 `{ "error": { "code", "error_code", "message" } }` 里的状态码类别与原因。
fn error(body: &serde_json::Value) -> (&str, &str) {
    (
        body["error"]["code"].as_str().unwrap_or_default(),
        body["error"]["error_code"].as_str().unwrap_or_default(),
    )
}

#[tokio::test]
async fn export_route_is_registered_for_v2_only() {
    let dir = tempfile::tempdir().unwrap();
    let (_stack, routes) = mount(dir.path()).await;
    assert!(
        routes
            .router(Method::POST, "/api/v2/session/{session_id}/export")
            .is_some(),
        "导出端点按设计是 v2-only 端点"
    );
    assert!(
        routes
            .router(Method::POST, "/api/v1/session/{session_id}/export")
            .is_none(),
        "v1 不提供导出端点"
    );
}

#[tokio::test]
async fn export_route_writes_a_text_file_into_the_session_directory() {
    let dir = tempfile::tempdir().unwrap();
    let (stack, routes) = mount(dir.path()).await;
    let sid = "11111111-1111-4111-8111-111111111111";
    seed_session(&stack, sid, &["first question", "second message"]).await;

    let (status, body) = post_export(&routes, sid, "", "{}").await;

    assert_eq!(status, StatusCode::OK, "{body}");
    // 没有标题时文件名取首条用户消息。
    assert_eq!(body["filename"], "first question.txt", "{body}");
    let file_path = PathBuf::from(body["filePath"].as_str().expect("filePath"));
    assert_eq!(
        file_path.canonicalize().unwrap(),
        stack
            .work
            .join("first question.txt")
            .canonicalize()
            .unwrap()
    );
    let text = std::fs::read_to_string(&file_path).unwrap();
    assert!(
        text.starts_with(&format!(
            "# codeagent session export\nsession: {sid}\ncwd: "
        )),
        "{text}"
    );
    assert_eq!(text.matches("## [").count(), 2_usize, "{text}");
    assert_eq!(body["messageCount"], 2.0_f64, "{body}");
    assert_eq!(body["byteSize"], text.len() as f64, "{body}");
    // 响应只含契约里的四个字段。
    assert_eq!(
        body.as_object().map(|object| object.len()),
        Some(4_usize),
        "{body}"
    );
}

#[tokio::test]
async fn export_route_honours_the_filename_body_field_and_the_directory_query() {
    let dir = tempfile::tempdir().unwrap();
    let (stack, routes) = mount(dir.path()).await;
    let sid = "22222222-2222-4222-8222-222222222222";
    seed_session(&stack, sid, &["hello"]).await;
    let elsewhere = dir.path().join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();

    let query = format!("?directory={}", url_encode(&elsewhere.to_string_lossy()));
    let (status, body) = post_export(&routes, sid, &query, r#"{"filename":"notes"}"#).await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["filename"], "notes.txt", "{body}");
    let file_path = PathBuf::from(body["filePath"].as_str().expect("filePath"));
    assert_eq!(
        file_path.canonicalize().unwrap(),
        elsewhere.join("notes.txt").canonicalize().unwrap()
    );
    // 会话目录里没有落下文件。
    assert_eq!(std::fs::read_dir(&stack.work).unwrap().count(), 0_usize);
}

#[tokio::test]
async fn export_route_maps_failures_to_the_designed_status_codes() {
    let dir = tempfile::tempdir().unwrap();
    let (stack, routes) = mount(dir.path()).await;
    let sid = "33333333-3333-4333-8333-333333333333";
    seed_session(&stack, sid, &["hello"]).await;
    let empty = "44444444-4444-4444-8444-444444444444";
    seed_session(&stack, empty, &[]).await;

    // 会话不存在或没有消息：404。
    let (status, body) =
        post_export(&routes, "55555555-5555-4555-8555-555555555555", "", "{}").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(
        error(&body),
        ("not_found", "session.export.not_found"),
        "{body}"
    );
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Session not found")
    );
    let (status, body) = post_export(&routes, empty, "", "{}").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(error(&body).1, "session.export.not_found", "{body}");

    // 不是纯文件名的文件名与非法会话 ID：400，且不产生任何文件。
    let (status, body) = post_export(&routes, sid, "", r#"{"filename":"../escape.txt"}"#).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        error(&body),
        ("invalid_request", "session.invalid_request"),
        "{body}"
    );
    // 不能当文件名的会话 ID：400。
    let (status, body) = post_export(&routes, "trailing.", "", "{}").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(error(&body).1, "session.invalid_request", "{body}");
    // 不是 UUID 形状但能当文件名的会话 ID：只是会话不存在，404。
    let (status, body) = post_export(&routes, "custom-session", "", "{}").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(error(&body).1, "session.export.not_found", "{body}");
    assert!(!dir.path().join("escape.txt").exists());

    // 目标文件已存在：409，原文件不变。
    std::fs::write(stack.work.join("taken.txt"), "original").unwrap();
    let (status, body) = post_export(&routes, sid, "", r#"{"filename":"taken"}"#).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        error(&body),
        ("file_write_failed", "session.export.file_write_failed"),
        "{body}"
    );
    assert_eq!(
        std::fs::read_to_string(stack.work.join("taken.txt")).unwrap(),
        "original"
    );

    // 契约的请求体拒绝未知字段。
    let (status, body) = post_export(&routes, sid, "", r#"{"recursive":true}"#).await;
    assert!(
        status.is_client_error(),
        "契约的请求体拒绝未知字段：{status} {body}"
    );
}

/// 最小可用的百分号编码：只处理路径里会出现的保留字符。
fn url_encode(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                encoded.push(char::from(byte));
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}
