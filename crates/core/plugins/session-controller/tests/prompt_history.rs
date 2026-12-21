//! 通过真实 HTTP 路由请求 `GET /api/v2/session/history`：目录过滤、会话优先、上限、入参校验、
//! 未鉴别与代次退役。历史文件由测试直接写入，模拟既有 `history.jsonl` 写入方。

use axum::{Router, body::Body, extract::Request, http::StatusCode, response::Response};
use codeagent_plugin_session_controller::{HistoryEntry, PromptHistoryConfig, PromptHistoryPlugin};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{FiberState, Runtime, ServiceVisibility};
use core_runtime_services::http_server::{HttpServerService, RequestPrincipal};
use core_wire::responses::session::SessionHistoryResponse200;
use std::path::PathBuf;
use tower::ServiceExt;

const HISTORY: &str = "/api/v2/session/history";

/// 带插件路由、未启动监听的宿主路由器。
struct Host {
    host: Runtime,
    /// 配置根所在临时目录；随 `Host` 一起回收，测试不留下文件。
    _directory: tempfile::TempDir,
    config_home: PathBuf,
    router: Router,
}

/// 准备用户级配置根并启动 HTTP 服务插件；插件在 [`Host::mount`] 时才注册端点。
async fn start() -> Host {
    let directory = tempfile::tempdir().expect("temporary directory");
    let config_home = directory.path().join("config");
    let host = Runtime::new(tokio::runtime::Handle::current());
    let context = host.context();
    let http = context
        .plugin(
            codeagent_plugin_http_server::HttpServerPlugin::bind(
                "127.0.0.1:0".parse().expect("valid loopback address"),
            )
            .expect("reserve the loopback port"),
            (),
        )
        .await
        .expect("HTTP server plugin");
    http.ready().await.expect("HTTP server ready");
    let router = context
        .reflect()
        .get::<HttpServerService>(ServiceVisibility::Published)
        .expect("HTTP service lookup")
        .expect("HTTP service published")
        .0
        .clone()
        .with_plugin_routes(Router::new());
    Host {
        host,
        _directory: directory,
        config_home,
        router,
    }
}

impl Host {
    /// 挂载输入历史插件；`config_home` 决定 `history.jsonl` 的位置。
    async fn mount(&self) -> cordis_plugin_sdk::FiberHandle {
        let context = self.host.context();
        let plugin = context
            .plugin(
                PromptHistoryPlugin,
                PromptHistoryConfig {
                    config_home: self.config_home.clone(),
                },
            )
            .await
            .expect("prompt history plugin");
        plugin.ready().await.expect("prompt history ready");
        assert_eq!(plugin.state().state, FiberState::Active);
        plugin
    }

    /// 直接写入历史文件，模拟既有写入方留下的 JSONL。
    fn seed(&self, entries: &[(&str, f64, Option<&str>, &str)]) {
        std::fs::create_dir_all(&self.config_home).expect("create the history root");
        let mut text = String::new();
        for (display, timestamp, session_id, directory) in entries {
            let line = serde_json::json!({
                "display": display,
                "timestamp": timestamp,
                "sessionId": session_id,
                "directory": directory,
            });
            text.push_str(&line.to_string());
            text.push('\n');
        }
        std::fs::write(self.config_home.join("history.jsonl"), text).expect("write history");
    }

    /// 追加一段原始文本（用于构造损坏行）。
    fn append_raw(&self, raw: &str) {
        std::fs::create_dir_all(&self.config_home).expect("create the history root");
        let path = self.config_home.join("history.jsonl");
        let mut text = std::fs::read_to_string(&path).unwrap_or_default();
        text.push_str(raw);
        std::fs::write(path, text).expect("write history");
    }

    async fn get(&self, uri: &str) -> Response {
        let mut request = Request::builder()
            .method(axum::http::Method::GET)
            .uri(uri)
            .body(Body::empty())
            .expect("valid request");
        request.extensions_mut().insert(RequestPrincipal::Launcher);
        self.router
            .clone()
            .oneshot(request)
            .await
            .expect("route answers")
    }

    /// 不带调用者身份请求同一个端点。
    async fn get_anonymous(&self, uri: &str) -> Response {
        let request = Request::builder()
            .method(axum::http::Method::GET)
            .uri(uri)
            .body(Body::empty())
            .expect("valid request");
        self.router
            .clone()
            .oneshot(request)
            .await
            .expect("route answers")
    }
}

async fn body_json(response: Response) -> serde_json::Value {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read the body");
    serde_json::from_slice(&bytes).expect("body is JSON")
}

async fn history_entries(
    response: Response,
) -> Vec<core_wire::responses::session::SessionHistoryEntry> {
    assert_eq!(response.status(), StatusCode::OK);
    let body = body_json(response).await;
    // 响应体必须能被契约类型原样解码，避免只靠 JSON 字面量自洽。
    serde_json::from_value::<SessionHistoryResponse200>(body)
        .expect("body matches the session history contract")
        .entries
}

fn displays(entries: &[core_wire::responses::session::SessionHistoryEntry]) -> Vec<&str> {
    entries.iter().map(|entry| entry.display.as_str()).collect()
}

#[tokio::test]
async fn prompt_history_lists_only_the_requested_project() {
    let host = start().await;
    host.seed(&[
        ("older", 100.0, Some("s1"), "proj-a"),
        ("newer", 200.0, Some("s1"), "proj-a"),
        ("elsewhere", 300.0, Some("s1"), "proj-b"),
    ]);
    host.mount().await;

    let entries = history_entries(host.get(&format!("{HISTORY}?directory=proj-a")).await).await;
    assert_eq!(displays(&entries), ["newer", "older"]);
    assert_eq!(entries[0].timestamp, 200.0);
}

#[tokio::test]
async fn prompt_history_prioritizes_the_current_session() {
    let host = start().await;
    host.seed(&[
        ("current-old", 100.0, Some("current"), "proj"),
        ("other-mid", 300.0, Some("other"), "proj"),
        ("current-new", 200.0, Some("current"), "proj"),
        ("other-old", 150.0, Some("other"), "proj"),
    ]);
    host.mount().await;

    let entries = history_entries(
        host.get(&format!("{HISTORY}?directory=proj&sessionId=current"))
            .await,
    )
    .await;
    assert_eq!(
        displays(&entries),
        ["current-new", "current-old", "other-mid", "other-old"],
        "the current session comes first, then newest first"
    );

    // 不带会话时只按时间倒序，当前会话不再有任何优先。
    let entries = history_entries(host.get(&format!("{HISTORY}?directory=proj")).await).await;
    assert_eq!(
        displays(&entries),
        ["other-mid", "current-new", "other-old", "current-old"]
    );
}

#[tokio::test]
async fn prompt_history_applies_default_and_explicit_limits() {
    let host = start().await;
    let entries: Vec<(String, f64, Option<&str>, &str)> = (0..120)
        .map(|index| (format!("p-{index}"), f64::from(index), None, "proj"))
        .collect();
    let borrowed: Vec<(&str, f64, Option<&str>, &str)> = entries
        .iter()
        .map(|(display, timestamp, session, directory)| {
            (display.as_str(), *timestamp, *session, *directory)
        })
        .collect();
    host.seed(&borrowed);
    host.mount().await;

    let default_entries =
        history_entries(host.get(&format!("{HISTORY}?directory=proj")).await).await;
    assert_eq!(default_entries.len(), 100, "the default limit is 100");
    assert_eq!(default_entries[0].display, "p-119", "newest first");

    let limited =
        history_entries(host.get(&format!("{HISTORY}?directory=proj&limit=5")).await).await;
    assert_eq!(
        displays(&limited),
        ["p-119", "p-118", "p-117", "p-116", "p-115"]
    );
}

#[tokio::test]
async fn prompt_history_rejects_invalid_query() {
    let host = start().await;
    host.mount().await;

    for query in ["directory=proj&limit=0", "directory=proj&limit=501"] {
        let response = host.get(&format!("{HISTORY}?{query}")).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{query}");
        assert_eq!(
            body_json(response).await["error"]["error_code"],
            "session.invalid_request",
            "{query}"
        );
    }

    // 缺少必填的目录由查询提取器按同一错误码拒绝。
    let response = host.get(HISTORY).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = body_json(response).await;
    assert_eq!(body["error"]["error_code"], "session.invalid_request");
    assert_eq!(
        body["error"]["details"]["validation_errors"][0]["path"][0],
        "directory"
    );
}

#[tokio::test]
async fn prompt_history_requests_without_a_principal_are_refused() {
    let host = start().await;
    host.seed(&[("bound", 100.0, Some("s1"), "proj")]);
    host.mount().await;

    let response = host
        .get_anonymous(&format!("{HISTORY}?directory=proj"))
        .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        body_json(response).await["error"]["error_code"],
        "session.unauthorized"
    );
}

#[tokio::test]
async fn prompt_history_skips_damaged_lines() {
    let host = start().await;
    host.seed(&[("kept", 100.0, Some("s1"), "proj")]);
    host.append_raw("not json\n{\"timestamp\":5,\"directory\":\"proj\"}\n");
    host.mount().await;

    let entries = history_entries(host.get(&format!("{HISTORY}?directory=proj")).await).await;
    assert_eq!(displays(&entries), ["kept"]);
}

#[tokio::test]
async fn prompt_history_routes_vanish_after_retirement() {
    let host = start().await;
    host.seed(&[("kept", 100.0, Some("s1"), "proj")]);
    let plugin = host.mount().await;
    let before = host.get(&format!("{HISTORY}?directory=proj")).await;
    assert_eq!(before.status(), StatusCode::OK);

    tokio::time::timeout(std::time::Duration::from_secs(3), plugin.dispose())
        .await
        .expect("retirement finishes")
        .expect("retirement succeeds");
    let after = host.get(&format!("{HISTORY}?directory=proj")).await;
    assert_eq!(
        after.status(),
        StatusCode::NOT_FOUND,
        "the route is owned by the retired generation"
    );
}

/// 插件写成的时间戳可直接作为排序键；这里确认模型允许缺省目录与会话，兼容旧写入方。
#[test]
fn history_entry_serializes_the_existing_jsonl_shape() {
    let entry = HistoryEntry {
        display: "!ls".into(),
        timestamp: 42.0,
        session_id: Some("s1".into()),
        directory: "proj".into(),
    };
    let value = serde_json::to_value(&entry).expect("entry serializes");
    assert_eq!(
        value,
        serde_json::json!({
            "display": "!ls",
            "timestamp": 42.0,
            "sessionId": "s1",
            "directory": "proj",
        })
    );

    let legacy: HistoryEntry =
        serde_json::from_str("{\"display\":\"hi\",\"timestamp\":1}").expect("legacy line parses");
    assert_eq!(legacy.session_id, None);
    assert_eq!(legacy.directory, "");
}
