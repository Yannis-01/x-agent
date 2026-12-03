//! 从宿主公开接口验证 Cordis 模型注入、上下文传递、会话隔离和退出。

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::*;
use core_bootstrap::LocalService;
use core_contracts::{CancellationToken, KernelMessage};

/// 只接受测试预期的消息序列，会话历史缺失、串线或重复提交都会使断言失败。
struct RememberName;

impl ModelRequestDelegate for RememberName {
    async fn execute_model_request(
        &self,
        input: ModelRequestInput,
        _: CancellationToken,
    ) -> Result<ModelRequestOutput, ModelRequestFailure> {
        let dialogue: Vec<_> = input
            .messages
            .iter()
            .filter(|m| !matches!(m, KernelMessage::System(_)))
            .collect();
        let response = match dialogue.as_slice() {
            [KernelMessage::User(intro)] if intro == "我叫小林" => "记住了，小林。",
            [KernelMessage::User(question)] if question == "我叫什么名字？" => {
                "你还没告诉我名字。"
            }
            [
                KernelMessage::User(intro),
                KernelMessage::Assistant(reply),
                KernelMessage::User(question),
            ] if intro == "我叫小林"
                && reply == "记住了，小林。"
                && question == "我叫什么名字？" =>
            {
                "你叫小林。"
            }
            _ => {
                return Err(ModelRequestFailure::before_submit(
                    ModelRequestError::InvalidRequest("对话上下文与已完成的问答不符".into()),
                ));
            }
        };
        Ok(ModelRequestOutput {
            submitted: true,
            response: response.into(),
            ..Default::default()
        })
    }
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
        RememberName,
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

    for (session, input, expected) in [
        ("session", "我叫小林", "记住了，小林。"),
        ("session", "我叫什么名字？", "你叫小林。"),
        ("other-session", "我叫什么名字？", "你还没告诉我名字。"),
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
        assert_eq!(run.outcome, LoopOutcome::Completed);
        assert_eq!(run.reply.as_deref(), Some(expected));
        assert_eq!(run.usage.model_requests, 1);
        assert!(run.safe_exit);
    }

    server.serve_until(async {}).await.unwrap();
    assert_eq!(
        runtime
            .run_agent(request("session", "再见"))
            .await
            .unwrap_err(),
        AgentError::RuntimeClosed
    );
}
