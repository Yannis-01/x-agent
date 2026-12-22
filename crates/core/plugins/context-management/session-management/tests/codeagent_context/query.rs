//! `/context` 查询的 `post/context/query` waterfall：返回前派发，订阅方补齐字段。

use super::*;
use agent_plugin_http::Method;
use axum::{body::Body, extract::Request};
use codeagent_plugin_session_management::codeagent::compact_auto::config::AutoCompactConfig;
use codeagent_plugin_session_management::codeagent::context_token_meter::ContextTokenMeter;
use codeagent_plugin_session_management::plugin::codeagent::compact_auto::CompactAutoPlugin;
use context_management_contracts::context::service::ContextQueryResultEvent;
use context_management_contracts::session::MessageExt;
use context_management_contracts::session::MessageHeadExt;
use context_management_contracts::session_management::compact::{
    CompactApi, CompactEngine, CompactError, CompactRequest, CompactionCommitted, CompactionFailure,
};
use context_management_contracts::session_management::service::compact::CompactService;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

/// 转录存储只接受 UUID 形状的会话 ID。
const SESSION_ID: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
const V1: &str = "/api/v1/session/{sessionID}/context";
const V2: &str = "/api/v2/session/{sessionID}/context";

/// 向已注册的 router 发请求，返回状态码与 JSON 响应体。
async fn call(routes: &support::http::RecordedRoutes, path: &str) -> (u16, Value) {
    let router = routes
        .router(
            Method::GET,
            if path.starts_with("/api/v2/") { V2 } else { V1 },
        )
        .expect("the context endpoint should be registered");
    let request = Request::builder()
        .method(Method::GET)
        .uri(path)
        .body(Body::empty())
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    if status == 200 {
        serde_json::from_slice::<core_wire::responses::session::SessionContextResponse200>(&bytes)
            .expect("context response must decode with the SDK contract");
    }
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

/// 带写入时间的压缩边界：`/context` 报告的 `compact.last_compacted_at` 取它。
fn compact_boundary_at(id: &str, timestamp: &str) -> Message {
    Message::CompactBoundary(BoundaryMessage {
        head: MessageHead {
            id: MessageId(id.into()),
            timestamp: timestamp.to_owned(),
            ..MessageHead::new()
        },
    })
}

#[tokio::test]
async fn context_query_dispatches_the_post_query_waterfall() {
    let routes = support::http::RecordedRoutes::default();
    let fake = Arc::new(support::FakeSession::new());
    fake.register(&SessionId::from(SESSION_ID.to_owned()));
    let (_runtime, root, _context) = mounted_with_setup(fake, FakePrompt::new("SYS"), {
        let routes = routes.clone();
        move |root| async move {
            root.plugin(support::http::FakeHttpPlugin { routes }, ())
                .await
                .unwrap();
        }
    })
    .await;
    // 订阅方就是 compact-auto 的角色：拿到响应体后补上自己负责的字段。
    let _hook = subscribe(
        &root,
        Listener::<ContextQueryResultEvent>::around(|_, body: Value, next| {
            Box::pin(async move {
                let mut body = body;
                body["autoCompactThreshold"] = json!(4242_i64);
                next.run(body).await
            })
        }),
    )
    .await;
    let path = format!("/api/v1/session/{SESSION_ID}/context?directory=%2Ftmp&workspace=demo");
    let (status, body) = call(&routes, &path).await;
    assert_eq!(status, 200, "unexpected response: {body}");
    assert_eq!(
        body["autoCompactThreshold"], 4242_i64,
        "the waterfall subscriber's field should reach the response: {body}"
    );
    // 原有字段不受影响。
    assert_eq!(body["session_id"], SESSION_ID);
    assert!(body["maxTokens"].is_number());
}

#[tokio::test]
async fn context_query_without_subscribers_returns_the_plain_body() {
    let routes = support::http::RecordedRoutes::default();
    let fake = Arc::new(support::FakeSession::new());
    fake.register(&SessionId::from(SESSION_ID.to_owned()));
    let (_runtime, _root, _context) = mounted_with_setup(fake, FakePrompt::new("SYS"), {
        let routes = routes.clone();
        move |root| async move {
            root.plugin(support::http::FakeHttpPlugin { routes }, ())
                .await
                .unwrap();
        }
    })
    .await;
    let path = format!("/api/v1/session/{SESSION_ID}/context");
    let (status, body) = call(&routes, &path).await;
    assert_eq!(status, 200, "unexpected response: {body}");
    // 没有订阅方时字段保持契约里的空值，不报错。
    assert_eq!(body.get("autoCompactThreshold"), Some(&Value::Null));
    assert_eq!(body["attachments"], json!([]));
    assert!(body.get("compact").is_none());
    assert!(body.get("summary").is_none());
    let v2 = format!("/api/v2/session/{SESSION_ID}/context?directory=%2Ftmp&workspace=demo");
    let (status, second) = call(&routes, &v2).await;
    assert_eq!(status, 200);
    assert_eq!(second, body);
}

/// 不存在的会话：200 默认上下文，不打开/创建会话，也不产生上下文句柄。
#[tokio::test]
async fn context_query_unknown_session_returns_inactive_default_without_side_effects() {
    let routes = support::http::RecordedRoutes::default();
    let fake = Arc::new(support::FakeSession::new());
    let (_runtime, root, _context) = mounted_with_setup(fake, FakePrompt::new("SYS"), {
        let routes = routes.clone();
        move |root| async move {
            root.plugin(support::http::FakeHttpPlugin { routes }, ())
                .await
                .unwrap();
        }
    })
    .await;
    let missing = "non-existent-session-id-12345";
    let path = format!("/api/v2/session/{missing}/context?directory=%2Ftmp");
    let (status, body) = call(&routes, &path).await;
    assert_eq!(status, 200, "unexpected response: {body}");
    assert_eq!(body["session_id"], missing);
    assert_eq!(body["summary"], "Session not active");
    assert!(body["token_budget"].is_object(), "{body}");
    assert_eq!(body["token_budget"]["used"], 0, "{body}");
    assert_eq!(body["token_budget"]["available"], 0, "{body}");
    assert_eq!(body["token_budget"]["percentage"], 0, "{body}");
    assert_eq!(body["attachments"], json!([]));
    assert!(body.get("error").is_none(), "{body}");
    assert_eq!(
        body.as_object().map(serde_json::Map::len),
        Some(4_usize),
        "其他字段应缺省: {body}"
    );
    let sessions = root
        .service_snapshot::<SessionService>()
        .expect("SessionService should be published");
    assert!(
        !sessions
            .api
            .session_exists(&SessionId::from(missing))
            .await
            .expect("session existence query"),
        "查询上下文不应物化会话"
    );
}

#[tokio::test]
async fn context_query_carries_the_session_summary_and_attachments() {
    let routes = support::http::RecordedRoutes::default();
    let fake = Arc::new(support::FakeSession::new());
    fake.register(&SessionId::from(SESSION_ID.to_owned()));
    let mut summary = msg_with_text("compact-1", Message::User, "earlier summary");
    summary
        .head_mut()
        .meta
        .insert("isCompactSummary".to_owned(), serde_json::Value::Bool(true));
    let attachment = session_attachment_message(
        "attachment-1",
        "changed_files",
        json!({
            "path": "src/lib.rs",
        }),
    );
    let boundary = compact_boundary_at("compact-boundary-1", "2026-12-06T12:00:00+00:00");
    fake.set_messages(vec![boundary, summary, attachment]);
    let (_runtime, _root, _context) = mounted_with_setup(fake, FakePrompt::new("SYS"), {
        let routes = routes.clone();
        move |root| async move {
            root.plugin(support::http::FakeHttpPlugin { routes }, ())
                .await
                .unwrap();
        }
    })
    .await;
    let path = format!("/api/v1/session/{SESSION_ID}/context");
    let (status, body) = call(&routes, &path).await;
    assert_eq!(status, 200, "unexpected response: {body}");
    assert_eq!(body["summary"], "earlier summary", "{body}");
    assert_eq!(body["attachments"][0]["type"], "changed_files", "{body}");
    assert_eq!(body["attachments"][0]["path"], "src/lib.rs", "{body}");
    assert_eq!(
        body["compact"]["last_compacted_at"], "2026-12-06T12:00:00+00:00",
        "{body}"
    );
}

#[tokio::test]
async fn context_query_breaks_message_breakdown_down_by_type() {
    let routes = support::http::RecordedRoutes::default();
    let fake = Arc::new(support::FakeSession::new());
    fake.register(&SessionId::from(SESSION_ID.to_owned()));
    let call_msg = block_message(
        "call-1",
        Message::Assistant,
        MessageBlock::ToolUse {
            id: ToolCallId::new("tool-1"),
            name: "Read".into(),
            input: json!({ "file_path": "a.txt" }),
        },
    );
    let result_msg = block_message(
        "result-1",
        Message::Tool,
        MessageBlock::ToolResult {
            tool_use_id: ToolCallId::new("tool-1"),
            content: json!("r".repeat(400)),
            is_error: false,
        },
    );
    let attachment = session_attachment_message("attachment-1", "file", json!("a".repeat(400)));
    fake.set_messages(vec![call_msg, result_msg, attachment]);

    let (runtime, root) = support::runtime();
    root.plugin(support::FakeSessionPlugin, fake).await.unwrap();
    root.plugin(FakePromptPlugin, FakePrompt::new("SYS"))
        .await
        .unwrap();
    // 明细口径来自计量插件：挂上它，按类型明细才有真实数值。
    root.plugin(ContextTokenMeter::without_tokenizer(), ())
        .await
        .unwrap();
    root.plugin(
        support::http::FakeHttpPlugin {
            routes: routes.clone(),
        },
        (),
    )
    .await
    .unwrap();
    root.plugin(ContextPlugin, ContextPluginConfig::default())
        .await
        .unwrap();
    let _runtime = runtime;

    let path = format!("/api/v1/session/{SESSION_ID}/context");
    let (status, body) = call(&routes, &path).await;
    assert_eq!(status, 200, "unexpected response: {body}");
    let by_type = &body["messageBreakdown"]["toolCallsByType"];
    let read = by_type
        .as_array()
        .expect("toolCallsByType should be an array")
        .iter()
        .find(|item| item["name"] == "Read")
        .expect("Read should be listed");
    assert!(
        read["callTokens"].as_u64().unwrap_or_default() > 0,
        "{body}"
    );
    assert!(
        read["resultTokens"].as_u64().unwrap_or_default() > 0,
        "{body}"
    );
    let attachments = body["messageBreakdown"]["attachmentsByType"]
        .as_array()
        .expect("attachmentsByType should be an array");
    assert_eq!(attachments[0]["name"], "file", "{body}");
    assert!(
        attachments[0]["tokens"].as_u64().unwrap_or_default() > 0,
        "{body}"
    );
}

/// 黑盒用例里不被触达的压缩服务：阈值只读窗口与计量，不发起压缩。
#[derive(Clone, Copy)]
struct UnusedCompact;

impl CompactApi for UnusedCompact {
    fn request_compaction<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _request: CompactRequest,
    ) -> BoxFuture<'a, Result<CompactionCommitted, CompactionFailure>> {
        Box::pin(async {
            Err(CompactionFailure::Failed {
                kind: "engine",
                error: "a context query must not start a compaction".to_owned(),
                operation_id: "op".to_owned(),
            })
        })
    }

    fn generate_summary<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _request: CompactRequest,
    ) -> BoxFuture<
        'a,
        Result<
            context_management_contracts::session_management::compact::CompactSummary,
            CompactError,
        >,
    > {
        Box::pin(async { Err(CompactError::Engine("not used".to_owned())) })
    }

    fn register_engine(&self, _engine: Box<dyn CompactEngine>) -> Result<(), CompactError> {
        Ok(())
    }
}

async fn mount_meter(root: &cordis_plugin_sdk::Context, meter: FakeMeter) {
    root.plugin(
        FunctionPlugin::new(
            "test.black-box.meter",
            move |run: PluginRunContext, meter: Arc<FakeMeter>| async move {
                run.provide(Arc::new(ContextTokenMeterService {
                    api: Box::new((*meter).clone()),
                }))?;
                Ok::<_, ResourceError>(())
            },
        ),
        meter,
    )
    .await
    .unwrap();
}

async fn mount_compact(root: &cordis_plugin_sdk::Context) {
    root.plugin(
        FunctionPlugin::new(
            "test.black-box.compact",
            |run: PluginRunContext, _: Arc<()>| async move {
                run.provide(Arc::new(CompactService {
                    api: Box::new(UnusedCompact),
                }))?;
                Ok::<_, ResourceError>(())
            },
        ),
        (),
    )
    .await
    .unwrap();
}

/// 黑盒挂载：真实 `ContextPlugin` 注册 `/context` 路由，真实 `CompactAutoPlugin` 在响应前补字段；
/// 计量窗口由用例指定，模型运行时（声明窗口）刻意缺席，以断言阈值只取决于响应里的窗口。
async fn mounted_context_endpoint(
    fake: Arc<support::FakeSession>,
    window: u64,
) -> (cordis_plugin_sdk::Runtime, support::http::RecordedRoutes) {
    let routes = support::http::RecordedRoutes::default();
    let meter = FakeMeter::working(0, 0, 0, window);
    let (runtime, _root, _context) = mounted_with_setup(fake, FakePrompt::new("SYS"), {
        let routes = routes.clone();
        move |root| async move {
            root.plugin(
                support::http::FakeHttpPlugin {
                    routes: routes.clone(),
                },
                (),
            )
            .await
            .unwrap();
            mount_meter(&root, meter).await;
            mount_compact(&root).await;
            root.plugin(CompactAutoPlugin, AutoCompactConfig::default())
                .await
                .unwrap();
        }
    })
    .await;
    (runtime, routes)
}

/// `/context` 黑盒：阈值按响应里的窗口（会话当前模型）算，1M 窗口 ⇒ 987000。
#[tokio::test]
async fn context_endpoint_reports_the_threshold_of_the_response_window() {
    let _env = super::env_lock();
    let fake = Arc::new(support::FakeSession::new());
    fake.register(&SessionId::from(SESSION_ID.to_owned()));
    let (_runtime, routes) = mounted_context_endpoint(fake, 1_000_000).await;

    let path = format!("/api/v1/session/{SESSION_ID}/context");
    let (status, body) = call(&routes, &path).await;

    assert_eq!(status, 200, "unexpected response: {body}");
    assert_eq!(body["maxTokens"], 1_000_000_i64, "{body}");
    assert_eq!(body["autoCompactThreshold"], 900_000_i64, "{body}");
    assert_eq!(body["autoCompactBuffer"], 100_000_i64, "{body}");
    assert_eq!(body["isAutoCompactEnabled"], true, "{body}");
    assert_eq!(body["compact"]["available"], true, "{body}");
}

/// `/context` 黑盒：挂载后再设百分比覆写，端点返回的阈值随之变化。
#[tokio::test]
async fn context_endpoint_follows_the_pct_override_env() {
    let _env = super::env_lock();
    let fake = Arc::new(support::FakeSession::new());
    fake.register(&SessionId::from(SESSION_ID.to_owned()));
    let (_runtime, routes) = mounted_context_endpoint(fake, 1_000_000).await;

    // SAFETY: 用例持有环境变量锁，串行改动进程级开关。
    unsafe { std::env::set_var("CODEAGENT3_AUTOCOMPACT_PCT_OVERRIDE", "50") };
    let path = format!("/api/v1/session/{SESSION_ID}/context");
    let (status, body) = call(&routes, &path).await;
    // SAFETY: 同上；在断言前恢复，避免影响后续用例。
    unsafe { std::env::remove_var("CODEAGENT3_AUTOCOMPACT_PCT_OVERRIDE") };

    assert_eq!(status, 200, "unexpected response: {body}");
    assert_eq!(body["maxTokens"], 1_000_000_i64, "{body}");
    assert_eq!(body["autoCompactThreshold"], 500_000_i64, "{body}");
}

/// `/context` 黑盒：会话对模型选择器不可见时，端点按会话转录里的模型向模型服务查询窗口，
/// 不落到占位模型和计量服务的兜底窗口上。
#[tokio::test]
async fn context_endpoint_reads_the_window_of_the_transcript_model() {
    let _env = super::env_lock();
    let routes = support::http::RecordedRoutes::default();
    let fake = Arc::new(support::FakeSession::new());
    fake.register(&SessionId::from(SESSION_ID.to_owned()));
    let (_runtime, _root, _context) = mounted_with_setup(fake, FakePrompt::new("SYS"), {
        let routes = routes.clone();
        move |root| async move {
            root.plugin(support::http::FakeHttpPlugin { routes }, ())
                .await
                .unwrap();
            let _meter = root
                .plugin(
                    FakeMeterPlugin,
                    Arc::new(FakeMeter::working(1, 1, 1, 200_000)),
                )
                .await
                .unwrap();
            support::window_model::mount_transcript_model(&root, support::window_model::model_a())
                .await;
            support::window_model::mount_window_model_by_target(&root, 1_000_000, 4_096).await;
        }
    })
    .await;

    let path = format!("/api/v1/session/{SESSION_ID}/context");
    let (status, body) = call(&routes, &path).await;

    assert_eq!(status, 200, "unexpected response: {body}");
    assert_eq!(body["model"], "model-a", "{body}");
    assert_eq!(body["maxTokens"], 1_000_000_i64, "{body}");
}

/// `/context` 黑盒：会话在模型选择器里没有登记、转录里也没有保存模型时，端点按会话开新一轮时
/// 会用的初始模型向模型服务查询窗口，不落到占位模型和计量服务的兜底窗口上。
#[tokio::test]
async fn context_endpoint_reads_the_window_of_the_initial_model() {
    let _env = super::env_lock();
    let routes = support::http::RecordedRoutes::default();
    let fake = Arc::new(support::FakeSession::new());
    fake.register(&SessionId::from(SESSION_ID.to_owned()));
    let (_runtime, _root, _context) = mounted_with_setup(fake, FakePrompt::new("SYS"), {
        let routes = routes.clone();
        move |root| async move {
            root.plugin(support::http::FakeHttpPlugin { routes }, ())
                .await
                .unwrap();
            let _meter = root
                .plugin(
                    FakeMeterPlugin,
                    Arc::new(FakeMeter::working(1, 1, 1, 200_000)),
                )
                .await
                .unwrap();
            support::window_model::mount_initial_model_selector(
                &root,
                support::window_model::model_a(),
            )
            .await;
            support::window_model::mount_window_model_by_target(&root, 1_000_000, 4_096).await;
        }
    })
    .await;

    let path = format!("/api/v1/session/{SESSION_ID}/context");
    let (status, body) = call(&routes, &path).await;

    assert_eq!(status, 200, "unexpected response: {body}");
    assert_eq!(body["model"], "model-a", "{body}");
    assert_eq!(body["maxTokens"], 1_000_000_i64, "{body}");
}
