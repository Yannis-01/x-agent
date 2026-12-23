//! 派发层的行为：形态判定顺序、跨层深度边界、门控槽位归属与失败路径不泄漏。
//!
//! 这些用例驱动私有的 `DispatchLayer` 字段与 `route_and_gate` 的固定步骤，因此通过
//! `src/subagent/dispatch.rs` 里的 `#[cfg(test)]` + `#[path]` 入口挂进 lib 测试目标。
//! 门控是真实的 `DispatchGate`：每个用例都用 `gate.running()` 断言槽位有没有被占用。

use agent_runtime_contracts::execution_and_scheduling::AgentPresenter;
use std::path::PathBuf;
use std::sync::Arc;

use agent_runtime_contracts::runtime::ToolPolicy;
use core_contracts::SessionId;
use subagent_contracts::subagent::{DispatchInput, IsolationMode, RunMode, SubagentForm};

use crate::subagent::definition::general_purpose;

use super::*;

/// 内置通用代理定义：`agent_type` 未给出时的兜底。
fn general() -> ResolvedDefinition {
    general_purpose()
}

/// 具名定义（同步）：用来验证「具名优先于通用」。
fn named() -> ResolvedDefinition {
    ResolvedDefinition {
        definition_name: "reviewer".to_owned(),
        system_prompt: "you are reviewer".to_owned(),
        presenter: AgentPresenter {
            tool_policy: None,
            model: None,
            permission_mode: None,
            max_turns: None,

            ..AgentPresenter::default()
        },
        isolation: None,
        background: false,
        bubbles_asks: false,
    }
}

/// 自己声明 `background: true` 的定义。
fn background_definition() -> ResolvedDefinition {
    ResolvedDefinition {
        definition_name: "auditor".to_owned(),
        background: true,
        ..named()
    }
}

/// 主会话调用方：门控没有它的深度登记，等于从主会话派发。
fn caller() -> CallerContext {
    CallerContext {
        session_id: SessionId::from("parent"),
        agent_id: AgentId::from("lead"),
        agent_type: None,
    }
}

/// 由某个子代理发起的调用方；它的深度由门控台账给出。
fn caller_of(agent_id: &str) -> CallerContext {
    CallerContext {
        session_id: SessionId::from("parent"),
        agent_id: AgentId::from(agent_id),
        agent_type: None,
    }
}

/// 一次普通的同步派发请求。
fn input_default() -> DispatchInput {
    DispatchInput {
        description: "review".to_owned(),
        task_prompt: "review the diff".to_owned(),
        ..DispatchInput::default()
    }
}

/// 请求后台执行。
fn input_background() -> DispatchInput {
    DispatchInput {
        run_mode: Some(RunMode::Background),
        ..input_default()
    }
}

/// 显式请求继承父上下文。
fn input_inherit() -> DispatchInput {
    DispatchInput {
        run_mode: Some(RunMode::Fork),
        ..input_default()
    }
}

/// 显式请求静默的继承型 fork：静默与运行方式正交，形态仍由 `run_mode` 决定。
fn input_silent() -> DispatchInput {
    DispatchInput {
        silent: Some(true),
        ..input_inherit()
    }
}

/// 显式请求静默后台：静默不登记任务，因此不依赖后台能力。
fn input_silent_background() -> DispatchInput {
    DispatchInput {
        silent: Some(true),
        ..input_background()
    }
}

/// 显式请求继承、同时给了具名类型：路由优先级用它。
fn input_inherit_named() -> DispatchInput {
    DispatchInput {
        agent_type: Some("reviewer".to_owned()),
        ..input_inherit()
    }
}

/// 给具名定义的请求。
fn input_named() -> DispatchInput {
    DispatchInput {
        agent_type: Some("reviewer".to_owned()),
        ..input_default()
    }
}

/// 构造派发层；`task_runtime_available` 决定后台能不能用。
fn layer(task_runtime_available: bool) -> DispatchLayer {
    layer_with_gates(task_runtime_available, GateSettings::from_pairs(&[]))
}

/// 带自定义门控阈值的派发层。
fn layer_with_gates(task_runtime_available: bool, gates: GateSettings) -> DispatchLayer {
    DispatchLayer::new(
        Arc::new(DispatchGate::new(gates)),
        gates,
        task_runtime_available,
    )
}

#[tokio::test]
async fn the_router_prefers_inherit_then_named_then_the_general_definition() {
    let layer = layer(true);
    let caller = caller();

    // ① 显式继承优先于具名定义：带 `agent_type` 的继承请求仍然走继承型形态。
    assert_eq!(
        layer
            .decide_form(&input_inherit_named(), &named(), 0)
            .expect("inherit is available here"),
        SubagentForm::InheritFork
    );

    // ② 具名定义优先于通用：解析到的定义名一路进到执行计划。
    let named_dispatch = layer
        .route_and_gate(named(), &input_named(), &caller)
        .await
        .expect("a named definition is dispatchable");
    assert_eq!(named_dispatch.plan.definition_name, "reviewer");
    assert_eq!(named_dispatch.plan.form, SubagentForm::Sync);
    named_dispatch.slot.release();

    // ③ 没有类型时是通用代理。
    let general_dispatch = layer
        .route_and_gate(general(), &input_default(), &caller)
        .await
        .expect("the general definition is always dispatchable");
    assert_eq!(general_dispatch.plan.definition_name, "general-purpose");
    general_dispatch.slot.release();

    assert_eq!(layer.gate.running(&caller.session_id), 0);
}

#[tokio::test]
async fn a_nested_caller_may_not_dispatch_background_or_inherited() {
    let layer = layer(true);
    let nested = caller_of("nested");
    layer.gate.record_depth(&AgentId::from("nested"), 1);

    // 形态判定与整条链路都拒绝：嵌套层只能同步，不会静默降级成同步放行。
    for input in [input_background(), input_inherit()] {
        assert_eq!(
            layer
                .decide_form(&input, &general(), 1)
                .expect_err("a nested caller may only dispatch synchronously")
                .to_string(),
            "nested agents may only dispatch synchronously"
        );
        let error = layer
            .route_and_gate(general(), &input, &nested)
            .await
            .expect_err("a nested caller may only dispatch synchronously");
        assert_eq!(error, SubagentError::NestedAsyncSubagentNotAllowed);
        assert_eq!(error.code(), "nested_async_subagent_not_allowed");
    }
    assert_eq!(
        layer.gate.running(&nested.session_id),
        0,
        "a refused dispatch takes no slot"
    );
}

#[test]
fn background_degrades_to_sync_when_the_task_port_is_unavailable() {
    // 端口不可用：后台请求按同步执行，降级由 `SyncResult.actual_form` 标注。
    assert_eq!(
        layer(false)
            .decide_form(&input_background(), &general(), 0)
            .expect("a background request still produces a form"),
        SubagentForm::Sync
    );
    // 端口可用：保持后台。
    assert_eq!(
        layer(true)
            .decide_form(&input_background(), &general(), 0)
            .expect("a background request is available here"),
        SubagentForm::Background
    );

    // 定义自己声明后台时同理。
    assert_eq!(
        layer(false)
            .decide_form(&input_default(), &background_definition(), 0)
            .expect("a background definition still produces a form"),
        SubagentForm::Sync
    );
    assert_eq!(
        layer(true)
            .decide_form(&input_default(), &background_definition(), 0)
            .expect("a background definition is available here"),
        SubagentForm::Background
    );

    // 「整体禁用后台」与「端口可用」是与的关系：任一不满足都只能同步。
    let disabled = layer_with_gates(
        true,
        GateSettings {
            background_tasks_disabled: true,
            ..GateSettings::default()
        },
    );
    assert_eq!(
        disabled
            .decide_form(&input_background(), &general(), 0)
            .expect("a disabled host still produces a form"),
        SubagentForm::Sync
    );

    // 显式同步请求不看端口。
    let explicit_sync = DispatchInput {
        run_mode: Some(RunMode::Sync),
        ..input_default()
    };
    assert_eq!(
        layer(false)
            .decide_form(&explicit_sync, &general(), 0)
            .expect("an explicit sync request always produces a form"),
        SubagentForm::Sync
    );
}

/// 表单决定的后台能力写进配置快照：后台与两种 fork 关闭 allow_background，同步不写。
#[tokio::test]
async fn the_form_writes_the_background_capability_into_the_snapshot() {
    let layer = layer(true);
    let caller = caller();

    let background = layer
        .route_and_gate(general(), &input_background(), &caller)
        .await
        .expect("background dispatch is available");
    assert_eq!(
        background
            .plan
            .presenter
            .tool_policy
            .as_ref()
            .and_then(|policy| policy.allow_background),
        Some(false)
    );
    background.slot.release();

    let sync = layer
        .route_and_gate(general(), &input_default(), &caller)
        .await
        .expect("sync dispatch is available");
    assert_eq!(
        sync.plan
            .presenter
            .tool_policy
            .as_ref()
            .and_then(|policy| policy.allow_background),
        None
    );
    sync.slot.release();
}

#[tokio::test]
async fn inherit_fork_is_refused_before_any_session_is_created() {
    let layer = layer(false);
    let caller = caller();

    assert_eq!(
        layer
            .decide_form(&input_inherit(), &general(), 0)
            .expect_err("inherit requires the task runtime")
            .to_string(),
        "background execution is unavailable in this host"
    );

    let error = layer
        .route_and_gate(general(), &input_inherit(), &caller)
        .await
        .expect_err("inherit requires the task runtime");
    assert_eq!(error, SubagentError::BackgroundUnavailable);
    assert_eq!(error.code(), "background_unavailable");

    // 拒绝发生在门控之前：本层不建会话，唯一可观察的证据就是没有任何槽位被占用。
    assert_eq!(layer.gate.running(&caller.session_id), 0);
}

#[tokio::test]
async fn the_depth_limit_is_checked_across_layers() {
    let layer = layer(true);

    // 第 4 层的子代理派发第 5 层：主会话记 0，每嵌套一层加一，5 仍在默认上限内。
    let caller4 = caller_of("layer-4");
    layer.gate.record_depth(&AgentId::from("layer-4"), 4);
    let planned = layer
        .route_and_gate(general(), &input_default(), &caller4)
        .await
        .expect("depth 5 is still within the limit");
    assert_eq!(planned.plan.depth, 5);
    planned.slot.release();
    assert_eq!(layer.gate.running(&caller4.session_id), 0);

    // 已经到第 5 层的代理再派发就是深度 6：门控拒绝，且不留槽位。
    let caller5 = caller_of("layer-5");
    layer.gate.record_depth(&AgentId::from("layer-5"), 5);
    let error = layer
        .route_and_gate(general(), &input_default(), &caller5)
        .await
        .expect_err("depth 6 exceeds the limit");
    assert_eq!(
        error,
        SubagentError::NestedDepthExceeded { depth: 6, limit: 5 }
    );
    assert_eq!(
        error.to_string(),
        "nested agent depth 6 exceeds the limit 5"
    );
    assert_eq!(layer.gate.running(&caller5.session_id), 0);
}

#[tokio::test]
async fn the_plan_depth_is_the_caller_depth_plus_one_and_the_slot_is_returned() {
    let layer = layer(true);
    let caller = caller();

    let planned = layer
        .route_and_gate(general(), &input_default(), &caller)
        .await
        .expect("a main session dispatch is allowed");

    // 计划里的深度是调用方深度加一，主会话因此是 1。
    assert_eq!(planned.plan.depth, 1);
    assert_eq!(planned.plan.caller, caller);
    assert_eq!(planned.plan.parent_session_id, caller.session_id);
    assert_eq!(planned.plan.parent_agent_id, Some(caller.agent_id.clone()));
    assert_eq!(planned.plan.input, input_default());
    // 本层总是给出显式工具策略：`None` 的定义得到默认空策略，运行时会用上游缺省。
    assert!(planned.plan.presenter.tool_policy.is_some());
    // 标识是新铸的 UUID，深度台账按它登记，供下一层算 `depth + 1`。
    assert!(uuid::Uuid::parse_str(planned.plan.agent_id.as_str()).is_ok());
    assert_eq!(
        layer.gate.depth_of(&planned.plan.agent_id),
        Some(1),
        "the new agent depth is recorded for the next layer"
    );
    assert_eq!(layer.gate.running(&caller.session_id), 1);

    planned.slot.release();
    assert_eq!(layer.gate.running(&caller.session_id), 0);
}

#[tokio::test]
async fn failed_dispatches_do_not_leak_gate_slots() {
    let layer = layer(true);
    let caller = caller();

    // 挤满父会话的并发额度；这些槽位由用例自己持有到断言结束。
    let mut held = Vec::new();
    for _ in 0..10 {
        held.push(
            layer
                .gate
                .reserve(&caller.session_id, 1)
                .expect("one of the ten allowed slots"),
        );
    }

    // 连续 11 次并发超限派发全部失败，且一次也不占新槽位。
    for _ in 0..11 {
        let error = layer
            .route_and_gate(general(), &input_default(), &caller)
            .await
            .expect_err("the concurrency budget is exhausted");
        assert_eq!(error.code(), "concurrency_exceeded");
    }
    assert_eq!(layer.gate.running(&caller.session_id), 10);

    // 归还一个槽位后仍可派发：拒绝没有把计数改坏。
    held.pop().expect("a held slot").release();
    let planned = layer
        .route_and_gate(general(), &input_default(), &caller)
        .await
        .expect("the freed slot is usable");
    assert_eq!(planned.plan.depth, 1);
    planned.slot.release();

    held.clear();
    assert_eq!(layer.gate.running(&caller.session_id), 0);
}

#[tokio::test]
async fn explicit_input_overrides_win_over_the_definition() {
    // 调用方显式指定优先：定义只在未指定时生效。
    let layer = layer(true);
    let caller = caller();
    let input = DispatchInput {
        system_prompt: Some("caller prompt".to_owned()),
        tool_policy: Some(ToolPolicy {
            allow: Some(vec!["read".to_owned()]),
            deny: Vec::new(),
            ..ToolPolicy::default()
        }),
        permission_mode: Some("acceptEdits".to_owned()),
        max_turns: Some(3),
        isolation: Some(IsolationMode::Worktree),
        cwd: Some(PathBuf::from("C:/work")),
        ..input_default()
    };
    let mut resolved = named();
    resolved.system_prompt = "definition prompt".to_owned();
    resolved.presenter.permission_mode = Some("plan".to_owned());
    resolved.presenter.max_turns = Some(9);

    let planned = layer
        .route_and_gate(resolved, &input, &caller)
        .await
        .expect("explicit overrides are dispatchable");
    let plan = &planned.plan;
    assert_eq!(plan.system_prompt, "caller prompt");
    assert_eq!(
        plan.presenter.permission_mode.as_deref(),
        Some("acceptEdits")
    );
    assert_eq!(plan.presenter.max_turns, Some(3));
    assert_eq!(plan.isolation, Some(IsolationMode::Worktree));
    assert_eq!(plan.cwd, Some(PathBuf::from("C:/work")));
    // 工具策略来自调用方，并且仍然过 C-3 深度裁剪：白名单补上派发工具。
    let policy = plan
        .presenter
        .tool_policy
        .as_ref()
        .expect("the override is explicit");
    assert_eq!(
        policy.allow,
        Some(vec!["Agent".to_owned(), "read".to_owned()])
    );
    planned.slot.release();
    assert_eq!(layer.gate.running(&caller.session_id), 0);
}

#[tokio::test]
async fn an_internal_permission_mode_override_is_rejected() {
    let layer = layer(true);
    let input = DispatchInput {
        permission_mode: Some("bubble".to_owned()),
        ..input_default()
    };
    let error = layer
        .route_and_gate(general(), &input, &caller())
        .await
        .expect_err("bubble is declarable in a definition only, never as an override");
    assert_eq!(error.code(), "invalid_mode");
    assert_eq!(layer.gate.running(&caller().session_id), 0);
}

#[tokio::test]
async fn a_bubble_definition_carries_the_flag_without_a_session_mode() {
    let layer = layer(true);
    let mut bubble = named();
    bubble.bubbles_asks = true;

    let planned = layer
        .route_and_gate(bubble, &input_default(), &caller())
        .await
        .expect("a bubble definition is dispatchable");

    assert!(
        planned.plan.bubbles_asks,
        "the definition's bubble flag reaches the plan"
    );
    assert!(
        planned.plan.presenter.permission_mode.is_none(),
        "bubble is not a session mode: the coordinator fills the inherited mode"
    );
    planned.slot.release();
    assert_eq!(layer.gate.running(&caller().session_id), 0);
}

#[tokio::test]
async fn an_explicit_permission_mode_override_replaces_bubble() {
    let layer = layer(true);
    let mut bubble = named();
    bubble.bubbles_asks = true;
    let input = DispatchInput {
        permission_mode: Some("acceptEdits".to_owned()),
        ..input_default()
    };

    let planned = layer
        .route_and_gate(bubble, &input, &caller())
        .await
        .expect("an explicit mode is dispatchable");

    assert!(
        !planned.plan.bubbles_asks,
        "an explicit mode replaces the definition's bubble declaration"
    );
    assert_eq!(
        planned.plan.presenter.permission_mode.as_deref(),
        Some("acceptEdits")
    );
    planned.slot.release();
}

#[tokio::test]
async fn a_silent_fork_keeps_the_inherited_form_without_the_background_capability() {
    // 静默请求不登记任务，因此不需要任务运行时：宿主没有后台能力时照样判成继承型。
    let layer = layer(false);
    assert_eq!(
        layer
            .decide_form(&input_silent(), &general(), 0)
            .expect("a silent fork has a form"),
        SubagentForm::InheritFork
    );
    let planned = layer
        .route_and_gate(general(), &input_silent(), &caller())
        .await
        .expect("a silent fork is routable");
    assert_eq!(planned.plan.form, SubagentForm::InheritFork);
    planned.slot.release();
    assert_eq!(layer.gate.running(&caller().session_id), 0);
}

#[tokio::test]
async fn a_silent_background_keeps_its_form_and_is_not_downgraded() {
    // 非静默后台缺能力会降级同步；静默后台不登记任务，因此保留后台形态。
    let layer = layer(false);
    assert_eq!(
        layer
            .decide_form(&input_silent_background(), &general(), 0)
            .expect("a silent background request has a form"),
        SubagentForm::Background
    );
    let planned = layer
        .route_and_gate(general(), &input_silent_background(), &caller())
        .await
        .expect("a silent background request is routable");
    assert_eq!(planned.plan.form, SubagentForm::Background);
    assert!(planned.plan.is_silent());
    planned.slot.release();
}

#[tokio::test]
async fn a_silent_sync_request_is_rejected_as_an_input_error() {
    // Sync 不支持静默：显式同步请求与未给运行方式且定义未声明后台（最终落成同步）都拒绝，
    // 不生成计划、不占用槽位。
    let layer = layer(true);
    for (input, what) in [
        (
            DispatchInput {
                silent: Some(true),
                ..input_default()
            },
            "default run mode resolves to sync",
        ),
        (
            DispatchInput {
                run_mode: Some(RunMode::Sync),
                silent: Some(true),
                ..input_default()
            },
            "explicit sync request",
        ),
    ] {
        let error = layer.decide_form(&input, &general(), 0).expect_err(what);
        assert_eq!(error.code(), "silent_requires_async", "{what}");
        let error = layer
            .route_and_gate(general(), &input, &caller())
            .await
            .expect_err(what);
        assert_eq!(error.code(), "silent_requires_async", "{what}");
        assert_eq!(
            layer.gate.running(&caller().session_id),
            0,
            "a rejected silent sync request takes no gate slot: {what}"
        );
    }
}

#[tokio::test]
async fn a_silent_request_with_a_background_definition_stays_background() {
    // 未给运行方式时按定义：定义声明后台就是静默后台，而不是被当成同步拒绝。
    let layer = layer(false);
    let input = DispatchInput {
        silent: Some(true),
        ..input_default()
    };
    assert_eq!(
        layer
            .decide_form(&input, &background_definition(), 0)
            .expect("a silent request on a background definition has a form"),
        SubagentForm::Background
    );
    let planned = layer
        .route_and_gate(background_definition(), &input, &caller())
        .await
        .expect("a silent request on a background definition is routable");
    assert_eq!(planned.plan.form, SubagentForm::Background);
    assert!(planned.plan.is_silent());
    planned.slot.release();
}

#[tokio::test]
async fn a_nested_silent_fork_is_rejected_as_async() {
    // 静默的继承型是异步形态：嵌套层只能同步，这条规则同样生效。
    let layer = layer(true);
    let error = layer
        .decide_form(&input_silent(), &general(), 1)
        .expect_err("nested async subagents are not allowed");
    assert_eq!(
        error.code(),
        SubagentError::NestedAsyncSubagentNotAllowed.code()
    );
}
