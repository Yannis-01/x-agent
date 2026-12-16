//! `analyze_context` 的 `post/context/analyze` waterfall：各业务域回填自己负责的 token 明细。
//!
//! 明细的数据源不在 context 域，用例订阅方扮演业务域：一次把记忆文件、MCP 工具、agent 与
//! skill 四类明细都填上，验证回填到达 `analyze_context` 结果与 `/context` 的 HTTP 投影。

use super::*;
use agent_plugin_http::Method;
use axum::{body::Body, extract::Request};
use context_management_contracts::context::service::{ContextAnalyzeEvent, ContextAnalyzePayload};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

/// 转录存储只接受 UUID 形状的会话 ID。
const SESSION_ID: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
const ROUTE: (Method, &str) = (Method::GET, "/api/v1/session/{session_id}/context");

/// 业务域替身回填的四类明细：skill 与 MCP 都是逐条，MCP 含一条未加载项。
fn filled_details() -> TokenDetails {
    TokenDetails {
        memory_files: vec![MemoryFileTokenDetail {
            path: "/repo/AGENTS.md".to_owned(),
            r#type: "project".to_owned(),
            tokens: 300,
        }],
        mcp_tools: vec![
            McpToolTokenDetail {
                name: "mcp_search".to_owned(),
                tokens: 40,
                is_loaded: true,
            },
            McpToolTokenDetail {
                name: "mcp_lazy".to_owned(),
                tokens: 60,
                is_loaded: false,
            },
        ],
        agents: vec![AgentTokenDetail {
            agent_type: "reviewer".to_owned(),
            tokens: 90,
        }],
        skill_info: vec![
            SkillTokenDetail {
                name: "code-review".to_owned(),
                tokens: 120,
            },
            SkillTokenDetail {
                name: "rb-quick".to_owned(),
                tokens: 30,
            },
        ],
    }
}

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

/// 挂 HTTP 端点与明细订阅方；返回的句柄必须由用例持有到断言结束。
///
/// 订阅方在 `ContextPlugin` 挂载之后注册，与 `post/context/query` 的用例同一顺序。
async fn mounted_with_detail_hook(
    routes: support::http::RecordedRoutes,
) -> (Runtime, Context, Arc<ContextService>, FiberHandle) {
    let fake = Arc::new(support::FakeSession::new());
    fake.register(&SessionId::from(SESSION_ID.to_owned()));
    let (runtime, root, context) =
        mounted_with_setup(fake, FakePrompt::new("SYS"), move |root| async move {
            root.plugin(support::http::FakeHttpPlugin { routes }, ())
                .await
                .unwrap();
        })
        .await;
    let listener = subscribe(
        &root,
        Listener::<ContextAnalyzeEvent>::around(|_, payload: ContextAnalyzePayload, next| {
            Box::pin(async move {
                let mut payload = payload;
                payload.details = filled_details();
                next.run(payload).await
            })
        }),
    )
    .await;
    (runtime, root, context, listener)
}

#[tokio::test]
async fn analyze_context_keeps_the_details_filled_by_the_waterfall() {
    let routes = support::http::RecordedRoutes::default();
    let (_runtime, _root, context, _hook) = mounted_with_detail_hook(routes).await;
    let session_id = SessionId::from(SESSION_ID.to_owned());
    let handle = context
        .api
        .create_session_context(&session_id)
        .await
        .unwrap();

    let data = handle
        .analyze_context(&session_id, None, model())
        .await
        .unwrap();

    assert_eq!(data.memory_files.len(), 1);
    assert_eq!(data.memory_files[0].tokens, 300);
    assert_eq!(data.mcp_tools.len(), 2);
    assert_eq!(data.agents.len(), 1);
    assert_eq!(data.agents[0].agent_type, "reviewer");
    assert_eq!(data.skill_info.len(), 2);
    assert_eq!(data.skill_info[0].name, "code-review");
}

#[tokio::test]
async fn context_endpoint_projects_the_details_filled_by_the_waterfall() {
    let routes = support::http::RecordedRoutes::default();
    let (_runtime, _root, _context, _hook) = mounted_with_detail_hook(routes.clone()).await;
    let path = format!("/api/v1/session/{SESSION_ID}/context");

    let (status, body) = call(&routes, &path).await;

    assert_eq!(status, 200, "unexpected response: {body}");
    // skill 只出总量与条数：两条明细 120 + 30。
    assert_eq!(body["skills"]["skillCount"], json!(2));
    assert_eq!(body["skills"]["tokens"], json!(150));
    // MCP 逐工具，且只出已加载项。
    assert_eq!(body["mcpTools"].as_array().map(Vec::len), Some(1));
    assert_eq!(body["mcpTools"][0]["name"], json!("mcp_search"));
    assert_eq!(body["mcpTools"][0]["tokens"], json!(40));
    // agent 逐 agent，只算定义说明。
    assert_eq!(body["agents"][0]["agentType"], json!("reviewer"));
    assert_eq!(body["agents"][0]["tokens"], json!(90));
    // 记忆文件逐文件。
    assert_eq!(body["memoryFiles"][0]["path"], json!("/repo/AGENTS.md"));
    assert_eq!(body["memoryFiles"][0]["tokens"], json!(300));
}

/// `/context` 命令与 HTTP 端点共用 `analyze_context`：命令入口必须拿到同一份回填明细。
#[tokio::test]
async fn context_command_reuses_the_details_filled_by_the_waterfall() {
    let routes = support::http::RecordedRoutes::default();
    let (_runtime, _root, context, _hook) = mounted_with_detail_hook(routes).await;
    let session_id = SessionId::from(SESSION_ID.to_owned());
    context
        .api
        .create_session_context(&session_id)
        .await
        .unwrap();
    let args = parse_context_command("").expect("empty arguments are valid");

    let data = context
        .api
        .run_context_command(&session_id, args, model())
        .await
        .unwrap();

    assert_eq!(data.skill_info.len(), 2);
    assert_eq!(data.mcp_tools.len(), 2);
    assert_eq!(data.agents.len(), 1);
    assert_eq!(data.memory_files.len(), 1);
}

#[tokio::test]
async fn analyze_context_without_subscriber_keeps_empty_details() {
    let fake = Arc::new(support::FakeSession::new());
    fake.register(&SessionId::from(SESSION_ID.to_owned()));
    let (_runtime, _root, context) = mounted(fake).await;
    let session_id = SessionId::from(SESSION_ID.to_owned());
    let handle = context
        .api
        .create_session_context(&session_id)
        .await
        .unwrap();

    let data = handle
        .analyze_context(&session_id, None, model())
        .await
        .unwrap();

    assert!(data.memory_files.is_empty());
    assert!(data.mcp_tools.is_empty());
    assert!(data.agents.is_empty());
    assert!(data.skill_info.is_empty());
}
