//! 后台能力闸门：工具策略关闭后台能力时，模型调用与工具调用都不允许转后台。
//!
//! 用例驱动 loop 级私有的 `allow_background` 与两处 `CallContext` 组装点，因此通过
//! `src/v2/loop_runtime/mod.rs` 里的 `#[cfg(test)]` + `#[path]` 入口挂进 lib 测试目标；
//! 端到端的工具行为在 `tests/plugin.rs`。

use super::{LoopContext, LoopEngine, phases::model_request, policy::allow_background};
use agent_runtime_contracts::execution_and_scheduling::{
    AgentContext, AgentPresenter, LoopInput, Prompt, ToolPolicy,
};
use core_contracts::CancellationToken;
use std::sync::Arc;

/// 构造一个工具策略为 `tool_policy` 的运行输入。
fn input(tool_policy: Option<ToolPolicy>) -> LoopInput {
    LoopInput {
        runtime_id: "runtime".into(),
        session_id: "session".into(),
        agent_instance_id: "instance".into(),
        submission_id: "submission".into(),
        run_id: "run".into(),
        prompt: Prompt::text("test"),
        is_mute: None,
        agent_context: Arc::new(AgentContext {
            presenter: AgentPresenter {
                tool_policy,
                ..AgentPresenter::default()
            },
            ..AgentContext::default()
        }),
        cancellation: CancellationToken::new(),
        origin: agent_runtime_contracts::execution_and_scheduling::InputOrigin::User,
        limits: agent_runtime_contracts::execution_and_scheduling::LoopLimits::default(),
    }
}

/// 声明了后台能力的策略。
fn policy(allow_background: Option<bool>) -> Option<ToolPolicy> {
    Some(ToolPolicy {
        allow_background,
        ..ToolPolicy::default()
    })
}

/// 未声明能力位（主代理、同步子代理与其他来源）照常允许后台。
#[test]
fn an_undeclared_background_capability_allows_background_work() {
    for tool_policy in [None, policy(None), policy(Some(true))] {
        let label = format!("{tool_policy:?}");
        let run = input(tool_policy);
        assert!(allow_background(&run), "{label}");
        assert!(
            model_request::call_context(&run, None).allow_background,
            "the model call context of {label}"
        );
        let ctx = LoopContext::for_test(run);
        assert!(
            LoopEngine::new()
                .tool_request_context(&ctx, None)
                .allow_background,
            "the tool call context of {label}"
        );
    }
}

/// 策略关闭后台能力时，模型调用与工具调用都不允许转后台。
#[test]
fn a_disabled_background_capability_forbids_background_work() {
    let run = input(policy(Some(false)));
    assert!(!allow_background(&run));
    assert!(!model_request::call_context(&run, None).allow_background);
    let ctx = LoopContext::for_test(run);
    assert!(
        !LoopEngine::new()
            .tool_request_context(&ctx, None)
            .allow_background
    );
}

#[test]
fn model_deadline_does_not_limit_attempts_or_change_tool_cancellation() {
    use std::time::{Duration, Instant};
    let run = input(None);
    let before = Instant::now();
    let model = model_request::call_context(&run, None);
    let ctx = LoopContext::for_test(run.clone());
    let tool = LoopEngine::new().tool_request_context(&ctx, None);
    assert!(model.deadline > before + Duration::from_secs(1800));
    assert!(tool.deadline >= before + Duration::from_secs(600));
    assert!(tool.deadline <= Instant::now() + Duration::from_secs(600));
    assert!(!model.is_cancelled());
    run.cancellation.cancel();
    assert!(model.is_cancelled());
}
