//! 从宿主公开接口验证 Cordis 模型注入、上下文传递、会话隔离和退出。

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::*;
use cordis_rs::Service;
use core_bootstrap::LocalService;
use futures_util::{StreamExt, stream};
use model_access_contracts::{
    inference::{AdapterCall, BlockHeader, Chunk, ChunkStream, ContentBlock, MessageContent, Role},
    services::LlmRuntimeService,
};
use std::{net::SocketAddr, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[path = "../../../crates/core/bootstrap/tests/support/agent_model.rs"]
mod agent_model;

fn remember_name(call: AdapterCall) -> ChunkStream {
    let dialogue: Vec<_> = call
        .messages
        .iter()
        .map(|message| match &message.content {
            MessageContent::Text(text) => (&message.role, text.as_str()),
            other => panic!("unexpected message content: {other:?}"),
        })
        .collect();
    let response = match dialogue.as_slice() {
        [(Role::User, "我叫小林")] => "记住了，小林。",
        [(Role::User, "我叫什么名字？")] => "你还没告诉我名字。",
        [
            (Role::User, "我叫小林"),
            (Role::Assistant, "记住了，小林。"),
            (Role::User, "我叫什么名字？"),
        ] => "你叫小林。",
        other => panic!("对话上下文与已完成的问答不符: {other:?}"),
    };
    stream::iter([agent_model::text_reply(response.into())]).boxed()
}

/// 使用真实的 LocalService 启动、查询和关闭 Cordis 服务，仅替换模型请求。
#[tokio::test]
async fn writable_runtime_answers_a_follow_up_from_the_same_session() {
    let data = tempfile::tempdir().unwrap();
    let server = LocalService::open_with_agent_model(
        data.path(),
        "127.0.0.1:0".parse().unwrap(),
        "runtime-v2-server-token",
        &Default::default(),
        agent_model::TestModel(remember_name),
    )
    .await
    .unwrap();
    let runtime = server.agent_runtime().unwrap();
    let request = |session: &str, text| {
        RunAgentRequest::new(
            session.into(),
            Prompt::text(text),
            AgentOptions::new("a".into(), "assistant"),
        )
    };

    let session_id = "00000000-0000-4000-8000-000000000001";
    let other_session_id = "00000000-0000-4000-8000-000000000002";
    for (session, input, expected) in [
        (session_id, "我叫小林", "记住了，小林。"),
        (session_id, "我叫什么名字？", "你叫小林。"),
        (other_session_id, "我叫什么名字？", "你还没告诉我名字。"),
    ] {
        let receipt = runtime
            .api
            .run_agent(request(session, input))
            .await
            .unwrap();
        let report = runtime
            .api
            .wait_submission(&session.into(), &receipt.submission_id)
            .await
            .unwrap();
        let SubmissionOutcome::Executed(run) = report.outcome else {
            panic!("已受理的对话没有执行")
        };
        assert_eq!(run.outcome, LoopOutcome::Completed, "{:?}", run.errors);
        assert_eq!(run.reply.as_deref(), Some(expected));
        assert_eq!(run.usage.model_requests, 1);
        assert!(run.safe_exit);
    }

    server.serve_until(async {}).await.unwrap();
    assert_eq!(
        runtime
            .api
            .run_agent(request(session_id, "再见"))
            .await
            .unwrap_err(),
        AgentError::RuntimeClosed
    );
}

/// 向运行中的本机服务发送一次请求，返回完整的 HTTP/1.1 响应文本。
async fn request(
    address: SocketAddr,
    method: &str,
    path: &str,
    bearer: Option<&str>,
    body: &str,
) -> String {
    let mut connection = tokio::net::TcpStream::connect(address).await.unwrap();
    let authorization = bearer.map_or(String::new(), |token| {
        format!("Authorization: Bearer {token}\r\n")
    });
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\n{authorization}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    connection.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    tokio::time::timeout(
        Duration::from_secs(5),
        connection.read_to_string(&mut response),
    )
    .await
    .unwrap()
    .unwrap();
    response
}

/// 拆出状态行和响应体；响应体按 JSON 解析，既可能是对象，也可能是单独的值。
fn status_and_body(response: &str) -> (&str, serde_json::Value) {
    let status = response.split("\r\n").next().unwrap_or_default();
    let body = response
        .split_once("\r\n\r\n")
        .map_or("", |(_, body)| body)
        .trim();
    (
        status,
        serde_json::from_str(body)
            .unwrap_or_else(|error| panic!("body is not JSON ({error}): {body}")),
    )
}

/// 两条会话控制路由由 session-controller 插件注册：真实宿主启动后可经 HTTP 访问，
/// 并且同样受宿主访问中间件的凭据检查约束。
#[tokio::test]
async fn session_controller_routes_are_served_by_the_running_host() {
    const TOKEN: &str = "session-controller-server-token";
    const SESSION: &str = "00000000-0000-4000-8000-000000000011";
    const MODEL_MESSAGE_ID: &str = "test-model-reply";
    let data = tempfile::tempdir().unwrap();
    let mut service = LocalService::open(data.path(), "127.0.0.1:0".parse().unwrap(), TOKEN)
        .await
        .unwrap();
    service
        .mount_plugin(
            LlmRuntimeService::NAME.into(),
            agent_model::TestModel(|_| {
                let block = ContentBlock::Text {
                    text: "已收到".into(),
                    citations: None,
                    cache_control: None,
                };
                stream::iter([
                    Chunk::BlockStart(BlockHeader {
                        attempt_id: 1,
                        message_id: Some(MODEL_MESSAGE_ID.into()),
                        model_request_id: None,
                        generation: None,
                        resolved_model_id: "test-model".into(),
                        resolved_model_name: None,
                        logical_model_id: None,
                        logical_model_name: None,
                    }),
                    Chunk::BlockCompleted {
                        block_index: 0,
                        block,
                    },
                    agent_model::text_reply("已收到".into()),
                ])
                .boxed()
            }),
            (),
        )
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let running = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    // 服务开始监听后还要完成路由装配；健康检查通过后才发送业务请求。
    tokio::time::timeout(Duration::from_secs(5), async {
        while !request(address, "GET", "/health", None, "")
            .await
            .starts_with("HTTP/1.1 200")
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the host must become ready");

    // 插件路由在进入处理函数前先核对会话是否可见，所以先通过宿主创建会话。
    let new_session = serde_json::json!({ "sessionId": SESSION }).to_string();
    let created = request(
        address,
        "POST",
        "/api/v1/session",
        Some(TOKEN),
        &new_session,
    )
    .await;
    assert!(created.starts_with("HTTP/1.1 200"), "{created}");

    let prompt_path = format!("/api/v2/session/{SESSION}/prompt_async");
    let body = r#"{"parts":[{"type":"text","text":"我叫小林"}]}"#;
    let refused = request(address, "POST", &prompt_path, None, body).await;
    assert!(refused.starts_with("HTTP/1.1 401"), "{refused}");

    let accepted = request(address, "POST", &prompt_path, Some(TOKEN), body).await;
    let (status, receipt) = status_and_body(&accepted);
    assert!(status.starts_with("HTTP/1.1 202"), "{accepted}");
    assert_eq!(receipt["status"], "started", "{receipt}");

    let messages_path = format!("/api/v1/session/{SESSION}/message");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let response = request(address, "GET", &messages_path, Some(TOKEN), "").await;
            let (status, messages) = status_and_body(&response);
            assert!(status.starts_with("HTTP/1.1 200"), "{response}");
            if let Some(assistant) = messages
                .as_array()
                .unwrap()
                .iter()
                .find(|message| message["role"] == "assistant")
            {
                assert_eq!(assistant["modelResponseID"], MODEL_MESSAGE_ID);
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the agent loop must persist the model message ID from the stream header");

    let abort_path = format!("/api/v2/session/{SESSION}/abort");
    // 提交后模型立即答复，中止请求到达时通常已没有活动任务；未受理同样是成功响应。
    let aborted = request(address, "POST", &abort_path, Some(TOKEN), "").await;
    let (status, aborted) = status_and_body(&aborted);
    assert!(status.starts_with("HTTP/1.1 200"), "{status}");
    assert_eq!(aborted, serde_json::Value::Bool(false), "{aborted}");

    stop.send(()).unwrap();
    running.await.unwrap().unwrap();
}
