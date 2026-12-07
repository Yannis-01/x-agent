//! `/context` 查询的 `post/context/query` waterfall：返回前派发，订阅方补齐字段。

use super::*;
use agent_plugin_http::Method;
use axum::{body::Body, extract::Request};
use codeagent_plugin_session_management::codeagent::context_token_meter::ContextTokenMeter;
use context_management_contracts::context::service::ContextQueryResultEvent;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

/// 转录存储只接受 UUID 形状的会话 ID。
const SESSION_ID: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
const ROUTE: (Method, &str) = (Method::GET, "/api/v1/session/{session_id}/context");

/// 向已注册的 router 发请求，返回状态码与 JSON 响应体。
async fn call(routes: &support::http::RecordedRoutes, path: &str) -> (u16, Value) {
    let router = routes
        .router(ROUTE.0.clone(), ROUTE.1)
        .expect("the context endpoint should be registered");
    let request = Request::builder()
        .method(ROUTE.0)
        .uri(path)
        .body(Body::empty())
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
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
    let path = format!("/api/v1/session/{SESSION_ID}/context");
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
    assert!(body["autoCompactThreshold"].is_null(), "{body}");
}

#[tokio::test]
async fn context_query_carries_the_session_summary_and_attachments() {
    let routes = support::http::RecordedRoutes::default();
    let fake = Arc::new(support::FakeSession::new());
    fake.register(&SessionId::from(SESSION_ID.to_owned()));
    let mut summary = msg_with_text("compact-1", MessageRole::User, "earlier summary");
    summary
        .meta
        .insert("isCompactSummary".to_owned(), serde_json::Value::Bool(true));
    let mut attachment = msg("attachment-1", MessageRole::User);
    attachment.kind = MessageKind::Attachment;
    attachment.content = vec![MessageBlock::Attachment(json!({
        "type": "changed_files",
        "path": "src/lib.rs",
    }))];
    let mut boundary = msg("compact-boundary-1", MessageRole::System);
    boundary.kind = MessageKind::CompactBoundary;
    boundary.content = Vec::new();
    boundary.timestamp = "2026-12-06T12:00:00+00:00".to_owned();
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
    let mut call_msg = msg("call-1", MessageRole::Assistant);
    call_msg.content = vec![MessageBlock::ToolUse {
        id: ToolUseId("tool-1".into()),
        name: "Read".into(),
        input: json!({ "file_path": "a.txt" }),
    }];
    let mut result_msg = msg("result-1", MessageRole::Tool);
    result_msg.content = vec![MessageBlock::ToolResult {
        tool_use_id: ToolUseId("tool-1".into()),
        content: json!("r".repeat(400)),
        is_error: false,
    }];
    let mut attachment = msg("attachment-1", MessageRole::User);
    attachment.kind = MessageKind::Attachment;
    attachment.content = vec![MessageBlock::Attachment(json!({
        "type": "file",
        "content": "a".repeat(400),
    }))];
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
    root.plugin(ContextPlugin, ()).await.unwrap();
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
