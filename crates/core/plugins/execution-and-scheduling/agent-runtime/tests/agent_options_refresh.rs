//! 实例配置刷新：模型等运行期旋钮按「非空即刷新」落到下一个 Run，当前 Run 不受影响。

use agent_runtime_contracts::execution_and_scheduling::*;

mod support;
use support::gated::Fixture;

/// 同会话第二次声明不同模型：受理成功，下一个 Run 用新模型。
#[tokio::test]
async fn a_different_model_reaches_the_next_run() {
    let fixture = Fixture::start(true).await;
    let mut first = fixture.request("hello");
    first.agent_options.presenter.model = Some(ModelRef::new("provider", "model-a"));
    fixture.run_to_completion(first).await;
    let mut second = fixture.request("again");
    second.agent_options.presenter.model = Some(ModelRef::new("provider", "model-b"));
    fixture.run_to_completion(second).await;

    let recorded = fixture.recorded();
    assert_eq!(recorded.len(), 2);
    assert_eq!(
        recorded[0].agent_context.presenter.model,
        Some(ModelRef::new("provider", "model-a"))
    );
    assert_eq!(
        recorded[1].agent_context.presenter.model,
        Some(ModelRef::new("provider", "model-b")),
        "the refreshed model must reach the next run"
    );
    fixture
        .runtime
        .shutdown(ShutdownMode::Graceful)
        .await
        .unwrap();
}

/// 刷新落在受理点：正在运行的 Run 保持它开始时拿到的模型。
#[tokio::test]
async fn the_running_run_keeps_its_own_model() {
    let fixture = Fixture::start(false).await;
    let mut first = fixture.request("hello");
    first.agent_options.presenter.model = Some(ModelRef::new("provider", "model-a"));
    let first_receipt = fixture.runtime.run_agent(first).await.unwrap();
    fixture.gate.wait_started().await;

    let mut second = fixture.request("again");
    second.agent_options.presenter.model = Some(ModelRef::new("provider", "model-b"));
    second.steer = Some(false);
    let second_receipt = fixture.runtime.run_agent(second).await.unwrap();
    assert_eq!(
        second_receipt.disposition,
        RunDisposition::Queued { position: 1 }
    );
    assert_eq!(
        fixture.recorded().len(),
        1,
        "the queued input must not start a run before the first one settles"
    );
    fixture.gate.open_now();

    let handle = fixture.handle();
    handle.wait(first_receipt.submission_id).await.unwrap();
    handle.wait(second_receipt.submission_id).await.unwrap();
    let recorded = fixture.recorded();
    assert_eq!(
        recorded[0].agent_context.presenter.model,
        Some(ModelRef::new("provider", "model-a")),
        "the running run keeps the model it started with"
    );
    assert_eq!(
        recorded[1].agent_context.presenter.model,
        Some(ModelRef::new("provider", "model-b"))
    );
    fixture
        .runtime
        .shutdown(ShutdownMode::Graceful)
        .await
        .unwrap();
}

/// 未声明的字段沿用实例上的值：空串不覆盖系统提示词。
#[tokio::test]
async fn an_empty_system_prompt_does_not_clear_the_instance_prompt() {
    let fixture = Fixture::start(true).await;
    let mut first = fixture.request("hello");
    first.agent_options.system_prompt = "keep me".into();
    fixture.run_to_completion(first).await;
    fixture.run_to_completion(fixture.request("again")).await;

    let recorded = fixture.recorded();
    assert_eq!(recorded[1].agent_context.system_prompt, "keep me");
    fixture
        .runtime
        .shutdown(ShutdownMode::Graceful)
        .await
        .unwrap();
}

/// 未声明工具名单时不写回默认值，实例上收窄过的名单保持不变。
#[tokio::test]
async fn an_undeclared_tool_policy_keeps_the_narrowed_one() {
    let fixture = Fixture::start(true).await;
    let mut first = fixture.request("hello");
    first.agent_options.presenter.tool_policy = Some(ToolPolicy {
        allow: Some(vec!["bash".into()]),
        deny: Vec::new(),
        ..ToolPolicy::default()
    });
    fixture.run_to_completion(first).await;
    fixture.run_to_completion(fixture.request("again")).await;

    let recorded = fixture.recorded();
    assert_eq!(
        recorded[1].agent_context.presenter.tool_policy,
        Some(ToolPolicy {
            allow: Some(vec!["bash".into()]),
            deny: Vec::new(),
            ..ToolPolicy::default()
        })
    );
    fixture
        .runtime
        .shutdown(ShutdownMode::Graceful)
        .await
        .unwrap();
}

/// `agent_id` 是实例身份：改了就是另一个代理，不再复用这个实例。
#[tokio::test]
async fn a_different_agent_id_is_rejected() {
    let fixture = Fixture::start(true).await;
    fixture.run_to_completion(fixture.request("hello")).await;
    let mut other = fixture.request("again");
    other.agent_options.agent_id = "someone-else".into();
    assert_eq!(
        fixture.runtime.run_agent(other).await.unwrap_err(),
        AgentError::AgentOptionsConflict
    );
    assert_eq!(fixture.recorded().len(), 1);
    fixture
        .runtime
        .shutdown(ShutdownMode::Graceful)
        .await
        .unwrap();
}
