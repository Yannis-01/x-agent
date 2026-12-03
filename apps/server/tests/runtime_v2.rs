//! 从宿主公开接口验证 Cordis 模型注入、上下文传递、会话隔离和退出。

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::*;
use core_bootstrap::LocalService;
use futures_util::{StreamExt, stream};
use model_access_contracts::inference::{AdapterCall, ChunkStream, MessageContent, Role};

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
        let receipt = runtime.run_agent(request(session, input)).await.unwrap();
        let report = runtime
            .get(&session.into())
            .unwrap()
            .wait(receipt.submission_id)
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
            .run_agent(request(session_id, "再见"))
            .await
            .unwrap_err(),
        AgentError::RuntimeClosed
    );
}
