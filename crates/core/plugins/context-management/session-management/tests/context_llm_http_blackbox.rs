//! 三个 context LLM 端点的黑盒验证：真实监听 TCP，按 HTTP/1.1 发请求，再用 `core-wire` 的
//! DTO 反序列化响应。
//!
//! 与 `codeagent_context_prompt_*_http.rs` 那些用例的区别：那些直接 `Router::oneshot`，验证的是
//! handler 映射；这里把插件注册出来的 Router 挂到真实监听端口上，走完整 HTTP 栈（请求行、header、
//! body、状态码、`content-type`），并用契约层的请求/响应类型双向校验，确认线上格式与 `core-wire`
//! 一致（字段名、判别值、可空字段）。
//!
//! 三个端点都只在 v2 注册：v1 请求必须是 404，避免"设计稿写 v1|v2、实现偷偷补了 v1"这类漂移。

#[path = "support/mod.rs"]
mod support;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use agent_plugin_http::Method;
use codeagent_plugin_session_management::plugin::codeagent::context_prompt_optimize::ContextPromptOptimizePlugin;
use codeagent_plugin_session_management::plugin::codeagent::context_prompt_suggestion::ContextPromptSuggestionPlugin;
use codeagent_plugin_session_management::plugin::codeagent::context_recap::ContextRecapPlugin;
use cordis_plugin_sdk::{Context, InjectSpec, PluginRunContext, Runtime, sdk::FunctionPlugin};
use core_contracts::{ModelRole, SessionId};
use core_wire::requests::session::SessionRecapBody;
use core_wire::responses::global::OptimizePromptResponse;
use core_wire::responses::session::{RecapResponse, SuggestionResponse};
use model_access_contracts::services::LlmRuntime;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::runtime::Handle;

use self::support::fake_model::{Reply, fake_catalog, fake_model};
use self::support::http::{FakeHttpPlugin, RecordedRoutes, wait_for_routes};
use self::support::{FakeSession, FakeSessionPlugin, assistant_message, user_message};

const OPTIMIZE_PATH: &str = "/api/v2/global/optimize-prompt";
const SUGGESTION_PATH: &str = "/api/v2/session/{session_id}/suggestion";
const RECAP_PATH: &str = "/api/v2/session/{session_id}/recap";

/// 路径校验要求 UUID 形状的会话 ID。
const SESSION: &str = "11111111-2222-3333-4444-555555555555";

/// 装配好的黑盒环境：三个端点各自的监听地址。
struct Harness {
    _runtime: Runtime,
    optimize: SocketAddr,
    suggestion: SocketAddr,
    recap: SocketAddr,
}

impl Harness {
    /// 装配假会话、假模型目录、假 HTTP 注册与三个插件，并把注册出的 Router 挂到真实端口。
    async fn start(session: Arc<FakeSession>, reply: Reply) -> Self {
        let runtime = Runtime::new(Handle::current());
        let root: Context = runtime.context();
        root.plugin(FakeSessionPlugin, Arc::clone(&session))
            .await
            .unwrap();
        publish_catalog(&root, reply).await;
        let routes = RecordedRoutes::default();
        root.plugin(
            FakeHttpPlugin {
                routes: routes.clone(),
            },
            (),
        )
        .await
        .unwrap();
        root.plugin(ContextPromptOptimizePlugin, ()).await.unwrap();
        root.plugin(ContextPromptSuggestionPlugin, ())
            .await
            .unwrap();
        root.plugin(ContextRecapPlugin, ()).await.unwrap();
        assert!(
            wait_for_routes(&routes, 3).await,
            "三个端点都应完成注册，实际 {}",
            routes.len()
        );
        let optimize = serve(
            routes
                .router(Method::POST, OPTIMIZE_PATH)
                .expect("optimize 路由"),
        )
        .await;
        let suggestion = serve(
            routes
                .router(Method::POST, SUGGESTION_PATH)
                .expect("suggestion 路由"),
        )
        .await;
        let recap = serve(routes.router(Method::POST, RECAP_PATH).expect("recap 路由")).await;
        Self {
            _runtime: runtime,
            optimize,
            suggestion,
            recap,
        }
    }
}

/// 发布假模型目录（`codeagent.model.catalog`）。
async fn publish_catalog(root: &Context, reply: Reply) {
    let calls = Arc::default();
    let main = fake_model("main", ModelRole::Main, reply, &calls);
    let small = fake_model("small", ModelRole::Small, reply, &calls);
    let catalog = Arc::new(fake_catalog(&[main, small]));
    root.plugin(
        FunctionPlugin::new(
            "test.model-catalog",
            |run: PluginRunContext, catalog: Arc<Arc<LlmRuntime>>| async move {
                run.provide((*catalog).clone()).unwrap();
                Ok::<_, std::convert::Infallible>(())
            },
        )
        .inject(InjectSpec::none()),
        catalog,
    )
    .await
    .unwrap();
}

/// 把 Router 挂到 `127.0.0.1:0`，返回真实监听地址。
async fn serve(router: axum::Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定监听端口");
    let addr = listener.local_addr().expect("读取监听地址");
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    addr
}

/// 一次响应：状态码、`content-type` 与正文。
struct Response {
    status: u16,
    content_type: String,
    body: String,
}

/// 经 TCP 发一个 HTTP/1.1 请求并读完响应（`Connection: close`）。
async fn call(addr: SocketAddr, method: &str, path: &str, body: Option<&str>) -> Response {
    let mut stream = TcpStream::connect(addr).await.expect("连接监听端口");
    let body = body.unwrap_or("");
    let request = format!(
        "{method} {path} HTTP/1.1\r\n\
Host: 127.0.0.1\r\n\
Connection: close\r\n\
Content-Type: application/json\r\n\
Content-Length: {}\r\n\
\r\n\
{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.expect("写请求");
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.expect("读响应");
    let text = String::from_utf8(raw).expect("响应是 UTF-8");
    let (head, body) = text
        .split_once("\r\n\r\n")
        .unwrap_or_else(|| panic!("响应缺少头体分隔：{text}"));
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .unwrap_or_else(|| panic!("响应行非法：{head}"));
    let content_type = head
        .lines()
        .find_map(|line| {
            line.to_ascii_lowercase()
                .strip_prefix("content-type:")
                .map(|value| value.trim().to_owned())
        })
        .unwrap_or_default();
    Response {
        status,
        content_type,
        body: body.to_owned(),
    }
}

/// 注册会话并写入 `pairs` 组「用户问 / 助手答」。
fn seed(session: &FakeSession, pairs: usize) {
    session.register(&SessionId::from(SESSION));
    let mut messages = Vec::new();
    for index in 0..pairs {
        messages.push(user_message(&format!("u{index}"), "继续"));
        messages.push(assistant_message(&format!("a{index}"), "已处理"));
    }
    session.set_messages(messages);
}

// ─── optimize ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn optimize_endpoint_serves_a_core_wire_optimize_prompt_response() {
    let harness = Harness::start(
        Arc::new(FakeSession::new()),
        Reply::Text("请先检查登录流程"),
    )
    .await;
    let response = call(
        harness.optimize,
        "POST",
        OPTIMIZE_PATH,
        Some(r#"{"prompt":"check the login flow"}"#),
    )
    .await;

    assert_eq!(response.status, 200, "正文：{}", response.body);
    assert!(
        response.content_type.starts_with("application/json"),
        "content-type 应为 JSON：{}",
        response.content_type
    );
    // 契约层反序列化：字段名、判别值、可空字段都以 core-wire 为准。
    let parsed: OptimizePromptResponse =
        serde_json::from_str(&response.body).unwrap_or_else(|error| {
            panic!(
                "响应不符合 OptimizePromptResponse：{error}，正文：{}",
                response.body
            )
        });
    assert_eq!(
        parsed.result,
        core_wire::responses::global::OptimizePromptResponseResult::Ok
    );
    assert_eq!(parsed.text.as_deref(), Some("请先检查登录流程"));
    assert!(parsed.message.is_none());
}

#[tokio::test]
async fn optimize_endpoint_rejects_an_empty_prompt_with_the_api_error_envelope() {
    let harness = Harness::start(Arc::new(FakeSession::new()), Reply::Text("unused")).await;
    let response = call(
        harness.optimize,
        "POST",
        OPTIMIZE_PATH,
        Some(r#"{"prompt":"   "}"#),
    )
    .await;

    assert_eq!(
        response.status, 400,
        "空 prompt 是参数错误：{}",
        response.body
    );
    let envelope: serde_json::Value =
        serde_json::from_str(&response.body).expect("错误信封是 JSON");
    assert!(
        envelope.pointer("/error/code").is_some() && envelope.pointer("/error/message").is_some(),
        "错误信封应含 code/message：{}",
        response.body
    );
}

/// 请求体按 `core-wire` 的 `SessionOptimizePromptRequest` 校验：`deny_unknown_fields` 生效，
/// 可空的 `conversationContext` 只接受"缺席或字符串"，显式 `null` 被拒（契约的 `present` 语义）。
#[tokio::test]
async fn optimize_endpoint_enforces_the_core_wire_request_schema() {
    let harness = Harness::start(Arc::new(FakeSession::new()), Reply::Text("rewritten")).await;
    for (body, expected, why) in [
        (
            r#"{"prompt":"x","unexpected":1}"#,
            400,
            "未知字段应先被契约拒绝",
        ),
        (
            r#"{"prompt":"x","conversationContext":null}"#,
            400,
            "present 语义不接受显式 null",
        ),
        (
            r#"{"prompt":"x","conversationContext":"user: hi"}"#,
            200,
            "字符串上下文可用",
        ),
    ] {
        let response = call(harness.optimize, "POST", OPTIMIZE_PATH, Some(body)).await;
        assert_eq!(response.status, expected, "{why}；正文：{}", response.body);
    }
}

// ─── suggestion ────────────────────────────────────────────────────────────

#[tokio::test]
async fn suggestion_endpoint_serves_a_core_wire_suggestion_response() {
    let session = Arc::new(FakeSession::new());
    seed(&session, 2);
    let harness = Harness::start(Arc::clone(&session), Reply::Text("continue")).await;
    let response = call(
        harness.suggestion,
        "POST",
        &format!("/api/v2/session/{SESSION}/suggestion"),
        None,
    )
    .await;

    assert_eq!(response.status, 200, "正文：{}", response.body);
    let parsed: SuggestionResponse = serde_json::from_str(&response.body).unwrap_or_else(|error| {
        panic!(
            "响应不符合 SuggestionResponse：{error}，正文：{}",
            response.body
        )
    });
    assert_eq!(parsed.suggestion.as_deref(), Some("continue"));
    assert_eq!(parsed.prompt_id.as_deref(), Some("user_intent"));
    assert!(
        parsed
            .generation_request_id
            .as_deref()
            .is_some_and(|id| !id.is_empty())
    );
}

#[tokio::test]
async fn suggestion_endpoint_returns_all_null_when_a_gate_fails() {
    let session = Arc::new(FakeSession::new());
    // 只有一轮：`early_conversation` 门控。
    seed(&session, 1);
    let harness = Harness::start(Arc::clone(&session), Reply::Text("continue")).await;
    let response = call(
        harness.suggestion,
        "POST",
        &format!("/api/v2/session/{SESSION}/suggestion"),
        None,
    )
    .await;

    assert_eq!(response.status, 200, "门控未过仍是 200：{}", response.body);
    let parsed: SuggestionResponse =
        serde_json::from_str(&response.body).expect("响应应符合 SuggestionResponse");
    assert_eq!(parsed.suggestion, None);
    assert_eq!(parsed.prompt_id, None);
    assert_eq!(parsed.generation_request_id, None);
}

#[tokio::test]
async fn suggestion_endpoint_rejects_a_malformed_session_id() {
    let session = Arc::new(FakeSession::new());
    seed(&session, 2);
    let harness = Harness::start(Arc::clone(&session), Reply::Text("continue")).await;
    let response = call(
        harness.suggestion,
        "POST",
        "/api/v2/session/not-a-session/suggestion",
        None,
    )
    .await;

    assert_eq!(response.status, 400, "非法会话 ID：{}", response.body);
}

// ─── recap ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn recap_endpoint_serves_a_core_wire_recap_response() {
    let session = Arc::new(FakeSession::new());
    seed(&session, 5);
    let harness = Harness::start(
        Arc::clone(&session),
        Reply::Text("在迁移模块，下一步跑测试。"),
    )
    .await;
    // 请求体用契约类型序列化，确认 `trigger` / `language` 的线上取值。
    let body = serde_json::to_string(&SessionRecapBody {
        trigger: Some(core_wire::requests::session::SessionRecapRequestTrigger::Manual),
        language: Some(core_wire::requests::session::SessionRecapRequestLanguage::Zh),
    })
    .expect("序列化回顾请求体");
    let response = call(
        harness.recap,
        "POST",
        &format!("/api/v2/session/{SESSION}/recap"),
        Some(&body),
    )
    .await;

    assert_eq!(response.status, 200, "正文：{}", response.body);
    let parsed: RecapResponse = serde_json::from_str(&response.body).unwrap_or_else(|error| {
        panic!("响应不符合 RecapResponse：{error}，正文：{}", response.body)
    });
    assert_eq!(
        parsed.result,
        core_wire::responses::session::RecapResponseResult::Ok
    );
    assert_eq!(
        parsed.text.as_ref().and_then(|text| text.as_deref()),
        Some("在迁移模块，下一步跑测试。")
    );
    assert_eq!(parsed.session_id, SESSION);
    assert!(!parsed.operation_id.is_empty(), "operationId 供遥测关联");
}

#[tokio::test]
async fn recap_endpoint_returns_409_while_another_recap_is_in_flight() {
    let session = Arc::new(FakeSession::new());
    seed(&session, 5);
    // 模型慢回复，用第一次请求占住单飞凭证。
    let harness = Harness::start(
        Arc::clone(&session),
        Reply::After(Duration::from_millis(600), "在迁移模块。"),
    )
    .await;
    let path = format!("/api/v2/session/{SESSION}/recap");
    let first = call(harness.recap, "POST", &path, Some("{}"));
    let second = async {
        tokio::time::sleep(Duration::from_millis(120)).await;
        call(harness.recap, "POST", &path, Some("{}")).await
    };
    let (first, second) = tokio::join!(first, second);

    assert_eq!(first.status, 200, "第一次回顾应成功：{}", first.body);
    assert_eq!(
        second.status, 409,
        "同会话并发的第二次回顾应 409：{}",
        second.body
    );
}

#[tokio::test]
async fn recap_endpoint_is_not_registered_on_v1() {
    let session = Arc::new(FakeSession::new());
    seed(&session, 5);
    let harness = Harness::start(Arc::clone(&session), Reply::Text("在迁移模块。")).await;
    let response = call(
        harness.recap,
        "POST",
        &format!("/api/v1/session/{SESSION}/recap"),
        Some("{}"),
    )
    .await;

    assert_eq!(response.status, 404, "v1 不该有这条路由：{}", response.body);
}

// ─── 扫描复核补充：斜杠前缀与引用保留 / 建议过滤 / 手动回顾边界 ─────────────

/// AR-PO-02/03 的线上证据：斜杠命令前缀不交模型、原样回拼；模型回复里缺失的
/// `[Pasted text #N]` 引用追加到结果尾部，不被丢弃。
#[tokio::test]
async fn optimize_endpoint_keeps_the_slash_prefix_and_restores_missing_references() {
    // 模型只回正文：既不带斜杠前缀，也不带引用，二者都必须由服务端补回。
    let harness = Harness::start(Arc::new(FakeSession::new()), Reply::Text("Trim the log.")).await;
    let response = call(
        harness.optimize,
        "POST",
        OPTIMIZE_PATH,
        Some(r#"{"prompt":"/fix trim [Pasted text #1] please"}"#),
    )
    .await;

    assert_eq!(response.status, 200, "正文：{}", response.body);
    let parsed: OptimizePromptResponse = serde_json::from_str(&response.body)
        .unwrap_or_else(|error| panic!("响应不符合 OptimizePromptResponse：{error}"));
    let text = parsed.text.expect("ok 分支必须带 text");
    assert!(text.starts_with("/fix "), "斜杠前缀原样保留：{text}");
    assert!(text.contains("Trim the log."), "正文保留：{text}");
    assert!(
        text.ends_with("[Pasted text #1]"),
        "缺失引用追加到尾部：{text}"
    );
}

/// AR-PSG-03 的线上证据：模型给出的候选命中质量过滤时，端点仍返回 200 且三字段全 null。
#[tokio::test]
async fn suggestion_endpoint_returns_all_null_when_the_candidate_is_filtered() {
    let session = Arc::new(FakeSession::new());
    seed(&session, 2);
    // "All done" 命中 done 标记过滤，属于「有建议但被过滤」而不是门控未过。
    let harness = Harness::start(Arc::clone(&session), Reply::Text("All done")).await;
    let response = call(
        harness.suggestion,
        "POST",
        &format!("/api/v2/session/{SESSION}/suggestion"),
        None,
    )
    .await;

    assert_eq!(response.status, 200, "正文：{}", response.body);
    let parsed: SuggestionResponse = serde_json::from_str(&response.body)
        .unwrap_or_else(|error| panic!("响应不符合 SuggestionResponse：{error}"));
    assert_eq!(parsed.suggestion, None);
    assert_eq!(parsed.prompt_id, None);
    assert_eq!(parsed.generation_request_id, None);
}

/// AR-RECAP-01 的线上证据：对话轮次（模型回复加用户输入）低于 5 时返回 no-turn 并给出提示文案，
/// 且不调用模型（假模型只配置了慢回复也不会被等待）。
#[tokio::test]
async fn recap_endpoint_reports_no_turn_below_the_minimum() {
    let session = Arc::new(FakeSession::new());
    // 2 组「用户问 / 助手答」共 4 轮。
    seed(&session, 2);
    let harness = Harness::start(
        Arc::clone(&session),
        Reply::After(Duration::from_millis(50), "不应发生"),
    )
    .await;
    let response = call(
        harness.recap,
        "POST",
        &format!("/api/v2/session/{SESSION}/recap"),
        Some("{}"),
    )
    .await;

    assert_eq!(response.status, 200, "正文：{}", response.body);
    let parsed: RecapResponse = serde_json::from_str(&response.body)
        .unwrap_or_else(|error| panic!("响应不符合 RecapResponse：{error}"));
    assert_eq!(
        parsed.result,
        core_wire::responses::session::RecapResponseResult::NoTurn
    );
    let text = parsed
        .text
        .as_ref()
        .and_then(|text| text.as_deref())
        .unwrap_or("");
    assert!(text.contains("No enough message"), "轮次不足文案：{text}");
}
