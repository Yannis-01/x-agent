//! 会话经上下文插件获取，不存在时创建；核对调用顺序以及配置冲突的检查时机。

use agent_runtime_contracts::execution_and_scheduling::*;
use codeagent_plugin_agent_runtime::{AgentRuntimeController, DefaultLoopFactory};

mod support;
use support::ContextTestContext;

fn runtime(test_context: &ContextTestContext) -> AgentRuntimeController<DefaultLoopFactory> {
    AgentRuntimeController::with_delegates(
        test_context.ctx.clone(),
        RuntimeConfig::default(),
        DefaultLoopFactory::default(),
    )
    .unwrap()
}

fn request() -> RunAgentRequest {
    RunAgentRequest::new(
        "session".into(),
        Prompt::text("hello"),
        AgentOptions::new("agent".into(), "assistant"),
    )
}

/// 首次提交时先读取会话上下文，读到“未创建”后才创建。
#[tokio::test]
async fn first_input_reads_then_creates_the_session_context() {
    let test_context = support::context_test_context().await;
    let runtime = runtime(&test_context);
    runtime.run_agent(request()).await.unwrap();
    assert_eq!(test_context.context.events(), ["get", "create"]);
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 会话上下文只创建一次：同一实例的后续输入只读取，不再创建。
#[tokio::test]
async fn followup_inputs_reuse_the_session_context_without_creating_it() {
    let test_context = support::context_test_context().await;
    let runtime = runtime(&test_context);
    runtime.run_agent(request()).await.unwrap();
    runtime.run_agent(request()).await.unwrap();
    assert_eq!(
        test_context.context.events(),
        ["get", "create", "get"],
        "the follow-up must read the existing context instead of creating another"
    );
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 配置冲突应在访问会话服务之前返回。
#[tokio::test]
async fn conflicting_options_fail_before_a_session_query() {
    let test_context = support::context_test_context().await;
    let runtime = runtime(&test_context);
    runtime.run_agent(request()).await.unwrap();
    let before = test_context.context.events();
    let mut changed = request();
    changed.agent_options.system_prompt = "different instructions".into();
    assert_eq!(
        runtime.run_agent(changed).await.unwrap_err(),
        AgentError::AgentOptionsConflict
    );
    assert_eq!(
        test_context.context.events(),
        before,
        "a conflicting request must be rejected before the session is read"
    );
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}
