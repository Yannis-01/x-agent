//! 各执行形态的契约级行为：子会话参数、运行选项、任务登记、取消与失败的投影。
//!
//! 这些用例走真实的门控、定义层、派发层与执行实现（同步、后台与继承型；静默只对异步形态生效，
//! 同步静默在派发层被拒绝），
//! 只把上游服务换成 `tests/support` 里的内存替身；断言落在“替身记录了什么”与“返回值投影成什么”上，
//! 不依赖实现内部结构。

mod support;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use agent_runtime_contracts::execution_and_scheduling::AgentPresenter;
use agent_runtime_contracts::execution_and_scheduling::{
    AgentError, AgentKind, ErrorPhase, LoopError, LoopErrorReason, LoopOutcome, NotProcessedReason,
};
use context_management_contracts::context::PermissionMode;
use context_management_contracts::session::{ForkError, ForkMode, ForkOptions};
use core_contracts::{AgentId, SessionId};
use subagent_contracts::SubagentError;
use subagent_contracts::ports::{TaskKind, TaskTerminalStatus};
use subagent_contracts::subagent::{
    DispatchInput, DispatchResult, IsolationMode, ResultOwner, RunMode, Subagent, SubagentForm,
    SubagentMetadataLocation, SubagentStatus,
};
use subagent_management_contracts::{
    AgentConfig, AgentDefinition, AgentPermissionMode, AgentSource,
};
use support::harness::FixedParentMode;

use codeagent_plugin_subagent::subagent::definition::ResolvedDefinition;
use codeagent_plugin_subagent::subagent::result::SubagentResults;
use support::fake_services::{FakeTaskRuntime, FakeWorkspace, default_usage};
use support::harness::{
    Harness, background_input, caller, inherit_input, input, input_for, silent_background_input,
    silent_fork_input, silent_input,
};

/// 只改权限模式的具名定义；用于核对未知名称与未声明的兜底。
fn resolved_with_permission(mode: Option<&str>) -> ResolvedDefinition {
    ResolvedDefinition {
        definition_name: "reviewer".to_owned(),
        system_prompt: "You review changes.".to_owned(),
        presenter: AgentPresenter {
            tool_policy: None,
            model: None,
            permission_mode: mode.map(str::to_owned),
            max_turns: None,

            ..AgentPresenter::default()
        },
        isolation: None,
        background: false,
        bubbles_asks: false,
    }
}

/// 目录里的一份定义：只声明权限模式与系统提示，用于验证定义层到执行层的完整映射。
fn definition_with_permission(name: &str, mode: AgentPermissionMode) -> AgentDefinition {
    AgentDefinition {
        name: name.to_owned(),
        description: format!("Runs with {name}"),
        source: AgentSource::Project,
        path: String::new(),
        system_prompt: format!("You run as {name}."),
        config: AgentConfig {
            permission_mode: Some(mode),
            ..AgentConfig::default()
        },
    }
}

#[tokio::test]
async fn a_sync_dispatch_runs_one_session_and_projects_the_report() {
    let harness = Harness::new();
    let caller = caller();
    let request = input("say hi");

    let result = harness
        .dispatch_sync(request.clone(), caller.clone())
        .await
        .expect("the fake runtime completes the run");
    let plan = harness.last_plan().expect("a dispatch produces a plan");

    // 计划携带完整的调用方关系：父会话与父代理都来自调用方上下文，主会话派发也不例外。
    assert_eq!(plan.parent_session_id, caller.session_id);
    assert_eq!(plan.parent_agent_id, Some(caller.agent_id.clone()));
    assert_eq!(plan.depth, 1);
    assert_eq!(plan.form, SubagentForm::Sync);
    assert_eq!(plan.definition_name, "reviewer");
    assert_eq!(plan.input, request);

    let DispatchResult::Sync(sync) = result else {
        panic!("a sync dispatch returns the sync variant");
    };
    assert_eq!(sync.content.as_deref(), Some("done"));
    assert_eq!(sync.actual_form, SubagentForm::Sync);
    assert_eq!(sync.agent_id, plan.agent_id);
    assert_eq!(sync.tool_calls, 2);
    assert_eq!(sync.usage, default_usage());

    // 恰好一个子会话，参数与计划一一对应。
    let created = harness.session.created_sessions();
    assert_eq!(created.len(), 1);
    let params = &created[0];
    assert_eq!(
        params.session_id,
        Some(SessionId::from(plan.agent_id.as_str())),
        "the child session id is the subagent identity"
    );
    assert_eq!(params.parent_session_id, Some(caller.session_id.clone()));
    assert_eq!(params.agent.as_deref(), Some("reviewer"));
    assert_eq!(params.permission_mode, Some(PermissionMode::AcceptEdits));

    // 恰好一次提交；选项由计划逐字段装出来，来源是她固定标识。
    let requests = harness.runtime.requests();
    assert_eq!(requests.len(), 1);
    let sent = &requests[0];
    assert_eq!(
        sent.session_id,
        SessionId::from(plan.agent_id.as_str()),
        "the run targets the child session"
    );
    assert_eq!(sent.prompt.text, "say hi");
    assert_eq!(sent.agent_options.agent_id.as_str(), plan.agent_id.as_str());
    assert_eq!(
        sent.agent_options
            .parent_agent_id
            .as_ref()
            .map(|id| id.as_str()),
        Some(caller.agent_id.as_str())
    );
    assert_eq!(sent.agent_options.agent_name, plan.definition_name);
    assert_eq!(
        sent.agent_options.agent_type, "reviewer",
        "the requested agent type is carried as-is"
    );
    assert_eq!(sent.agent_options.system_prompt, plan.system_prompt);
    assert_eq!(
        sent.agent_options.presenter.tool_policy,
        plan.presenter.tool_policy
    );
    // 模型在计划里已经是运行期形状，执行层只做克隆。
    assert_eq!(sent.agent_options.presenter.model, plan.presenter.model);
    assert_eq!(sent.agent_options.source, "subagent");
    assert_eq!(
        sent.agent_options.agent_kind,
        Some(AgentKind::Sync),
        "the sync form is carried as the dispatch kind"
    );
    assert!(sent.agent_options.extras.is_empty());
    assert_eq!(sent.steer, None);
    // 定义里的轮次上限随计划进入运行请求，由 Runtime 的 Loop 执行；`None` 表示不额外限制。
    assert_eq!(plan.presenter.max_turns, Some(7));
    assert_eq!(sent.limits.max_turns, Some(7));
}

#[tokio::test]
async fn a_second_dispatch_with_different_agent_options_is_an_options_conflict() {
    let harness = Harness::new();
    let first = harness
        .dispatch_sync(input("say hi"), caller())
        .await
        .expect("the first dispatch completes");
    assert!(matches!(first, DispatchResult::Sync(_)));
    let plan = harness.last_plan().expect("a dispatch produces a plan");

    // 生产链路里每次派发都会新铸 `agent_id`，因此“同一身份、不同选项”只能由本用例手工
    // 复用计划来构造：真正的第二次派发会先在会话创建处撞上 `AlreadyExists`。保留这个场景是
    // 为了钉住执行层对运行时选项冲突的映射，不代表派发层会这样调用。
    //
    // 同一身份、同一份选项：实例复用检查通过，可以再次受理。
    harness
        .execute(plan.clone())
        .await
        .expect("identical options reuse the instance");

    // 只改一个字段：身份不变，选项逐字段比较在这里失败。
    let mut changed = plan.clone();
    changed.system_prompt = "You review changes twice.".to_owned();
    assert_eq!(
        changed.agent_id, plan.agent_id,
        "the conflicting run keeps the same subagent identity"
    );
    assert_ne!(changed.system_prompt, plan.system_prompt);
    assert_eq!(changed.definition_name, plan.definition_name);
    assert_eq!(changed.presenter.model, plan.presenter.model);
    assert_eq!(changed.presenter.tool_policy, plan.presenter.tool_policy);
    assert_eq!(changed.input, plan.input);

    let error = harness
        .execute(changed)
        .await
        .expect_err("a different option set conflicts with the first run");
    assert_eq!(error.code(), "runtime");
    assert!(
        matches!(error, SubagentError::Runtime { .. }),
        "the runtime error family carries the upstream code"
    );
    assert!(
        error.to_string().contains("agent.runtime.options_conflict"),
        "the upstream code is preserved in the detail: {error}"
    );

    // 三次执行各建一次子会话：冲突由运行时判定，不发生在会话创建之前。
    assert_eq!(harness.session.created_sessions().len(), 3);
    assert_eq!(
        harness.runtime.requests().len(),
        2,
        "the conflicting submission is never accepted"
    );
}

#[tokio::test]
async fn a_run_cancelled_before_start_is_reported_as_cancelled() {
    let harness = Harness::new();
    harness.runtime.script_cancelled_before_start();

    let error = harness
        .dispatch_sync(input("say hi"), caller())
        .await
        .expect_err("a cancelled run is not a success");
    assert_eq!(error, SubagentError::Cancelled);
    assert_eq!(error.code(), "cancelled");
}

#[tokio::test]
async fn a_submission_skipped_by_a_closing_runtime_is_reported_as_cancelled() {
    let harness = Harness::new();
    harness
        .runtime
        .script_not_processed(NotProcessedReason::Closing);

    let error = harness
        .dispatch_sync(input("say hi"), caller())
        .await
        .expect_err("a closing runtime does not start the input");
    assert_eq!(error, SubagentError::Cancelled);
}

#[tokio::test]
async fn a_failed_run_outcome_is_a_runtime_error_that_mentions_the_loop_failure() {
    let harness = Harness::new();
    harness.runtime.script_run_outcome(
        LoopOutcome::Failed,
        Some(""),
        vec![LoopError {
            turn_id: None,
            phase: ErrorPhase::ModelRequest,
            reason: LoopErrorReason::HandlerFailed,
            message: "the model request failed".to_owned(),
            retryable: false,
        }],
        default_usage(),
    );

    let error = harness
        .dispatch_sync(input("say hi"), caller())
        .await
        .expect_err("a failed run is not a success");
    let SubagentError::Runtime { detail, cause } = error else {
        panic!("a failed run maps to the runtime family");
    };
    assert_eq!(
        detail,
        "ModelRequest/HandlerFailed: the model request failed"
    );
    // 同一份报告给出两条通道：原文留在 `detail`，可外传的原因只有稳定标识。
    assert_eq!(cause.as_deref(), Some("loop.ModelRequest/HandlerFailed"));
}

#[tokio::test]
async fn an_existing_child_session_is_an_internal_error_not_a_missing_agent() {
    let harness = Harness::new();
    harness.session.script_already_exists();

    let error = harness
        .dispatch_sync(input("say hi"), caller())
        .await
        .expect_err("a retried dispatch identity is a bug");
    assert_eq!(
        error,
        SubagentError::Internal {
            detail: "session already exists".to_owned(),
        }
    );
}

#[tokio::test]
async fn an_unknown_or_absent_permission_mode_falls_back_to_the_session_default() {
    let harness = Harness::new();

    // 目录只能表达六个合法定义变体，未知名称只能经由定义形状直接构造；这里检查执行层
    // 不拿未知名称去猜一个模式。
    harness
        .dispatch_resolved(
            resolved_with_permission(Some("not_a_mode")),
            input("one"),
            caller(),
        )
        .await
        .expect("an unknown mode still dispatches");
    assert_eq!(
        harness
            .session
            .created_sessions()
            .last()
            .and_then(|params| params.permission_mode),
        None
    );

    // 未声明同样不提交：回退会话默认模式，具体取哪个由会话/宿主决定。
    harness
        .dispatch_resolved(resolved_with_permission(None), input("one"), caller())
        .await
        .expect("a missing mode still dispatches");
    assert_eq!(
        harness
            .session
            .created_sessions()
            .last()
            .and_then(|params| params.permission_mode),
        None
    );
}

#[tokio::test]
async fn every_definition_permission_mode_survives_the_definition_layer() {
    // 定义层把定义里的 camelCase 变体翻译成 `snake_case` 名称，执行层再把它翻译成会话
    // 契约的 `PermissionMode`；两段映射必须成对演进。手写 `ResolvedDefinition` 会跳过第一
    // 段，因此这里走真实目录：任一名称被改坏都会在会话参数上暴露为 `None`。
    let table = [
        (
            "default-mode",
            AgentPermissionMode::Default,
            PermissionMode::Default,
        ),
        ("plan-mode", AgentPermissionMode::Plan, PermissionMode::Plan),
        (
            "accept-edits",
            AgentPermissionMode::AcceptEdits,
            PermissionMode::AcceptEdits,
        ),
        (
            "dont-ask",
            AgentPermissionMode::DontAsk,
            PermissionMode::DontAsk,
        ),
        (
            "bypass-permissions",
            AgentPermissionMode::BypassPermissions,
            PermissionMode::BypassPermissions,
        ),
        ("auto-mode", AgentPermissionMode::Auto, PermissionMode::Auto),
    ];
    let definitions = table
        .iter()
        .map(|(name, mode, _)| definition_with_permission(name, *mode))
        .collect();
    let harness = Harness::with_definitions(definitions);

    for (name, _, expected) in table {
        harness
            .dispatch_sync(input_for(Some(name), "one"), caller())
            .await
            .expect("the catalogue definition resolves and runs");
        assert_eq!(
            harness
                .session
                .created_sessions()
                .last()
                .and_then(|params| params.permission_mode),
            Some(expected),
            "{name} keeps its permission mode through both mappings"
        );
    }
}

#[tokio::test]
async fn an_undeclared_subagent_mode_inherits_the_parent_session_mode() {
    // 定义未声明模式且调用方没有显式覆盖时，父会话当前模式是唯一的继承来源。
    let definitions = vec![AgentDefinition {
        name: "inherits-mode".to_owned(),
        description: "Runs without a declared mode".to_owned(),
        source: AgentSource::Project,
        path: String::new(),
        system_prompt: "You inherit permissions.".to_owned(),
        config: AgentConfig::default(),
    }];
    let mut harness = Harness::with_definitions(definitions);
    harness.parent_permission_mode = Some(Arc::new(FixedParentMode("bypassPermissions")));
    let subagent = harness.coordinator();
    subagent
        .dispatch(input_for(Some("inherits-mode"), "one"), caller())
        .await
        .expect("the fake runtime completes the inherited-mode dispatch");
    assert_eq!(
        harness
            .session
            .created_sessions()
            .last()
            .and_then(|params| params.permission_mode),
        Some(PermissionMode::BypassPermissions)
    );
}

#[tokio::test]
async fn a_declared_subagent_mode_wins_over_the_parent_session_mode() {
    // 子代理定义声明模式时保持定义值，父会话模式不能悄悄放宽或收紧它。
    let definitions = vec![definition_with_permission(
        "default-mode",
        AgentPermissionMode::Default,
    )];
    let harness = Harness::with_definitions(definitions);
    let subagent = harness.coordinator();
    subagent
        .dispatch(input_for(Some("default-mode"), "one"), caller())
        .await
        .expect("the fake runtime completes the declared-mode dispatch");
    assert_eq!(
        harness
            .session
            .created_sessions()
            .last()
            .and_then(|params| params.permission_mode),
        Some(PermissionMode::Default)
    );
}

#[tokio::test]
async fn an_unrequested_agent_type_falls_back_to_general_purpose_in_the_run_options() {
    let harness = Harness::new();

    // 计划里的定义名来自解析结果，请求本身没有声明类型：运行选项里 `agent_name` 用定义
    // 名，`agent_type` 用通用兜底，两者不混。
    let result = harness
        .dispatch_resolved(
            resolved_with_permission(None),
            input_for(None, "one"),
            caller(),
        )
        .await
        .expect("the general-purpose request runs");
    assert!(matches!(result, DispatchResult::Sync(_)));

    let requests = harness.runtime.requests();
    let sent = requests.last().expect("one submission");
    assert_eq!(sent.agent_options.agent_name, "reviewer");
    assert_eq!(sent.agent_options.agent_type, "general-purpose");
}

#[tokio::test]
async fn background_degrades_to_sync_when_the_task_runtime_is_disabled() {
    // 派发层按“宿主声明后台可用”产出 Background 计划；执行层发现端口不可用，于是降级同步。
    let harness = Harness::with_background(FakeTaskRuntime::disabled());
    let result = harness
        .dispatch_background(background_input(), caller())
        .await
        .expect("the degraded run completes synchronously");
    let plan = harness.last_plan().expect("a dispatch produces a plan");
    assert_eq!(
        plan.form,
        SubagentForm::Background,
        "the dispatcher did choose the background form"
    );

    let DispatchResult::Sync(sync) = result else {
        panic!("a disabled task runtime degrades the dispatch to sync");
    };
    assert_eq!(sync.actual_form, SubagentForm::Sync);
    assert_eq!(sync.agent_id, plan.agent_id);
    assert_eq!(sync.content.as_deref(), Some("done"));
    assert_eq!(harness.tasks.register_count(), 0, "no task was registered");
    assert_eq!(
        harness.tasks.register_attempts(),
        0,
        "the degradation never asks the task runtime to register"
    );
    assert_eq!(
        harness.session.created_sessions().len(),
        1,
        "the degraded path creates the child session exactly once"
    );
    assert_eq!(
        harness.runtime.wait_calls(),
        1,
        "the degraded path blocks until the terminal state"
    );
}

#[tokio::test]
async fn background_registers_a_task_and_returns_without_waiting() {
    let harness = Harness::with_background(FakeTaskRuntime::available());
    let caller = caller();
    let result = harness
        .dispatch_background(background_input(), caller.clone())
        .await
        .expect("the task runtime accepts the registration");
    let plan = harness.last_plan().expect("a dispatch produces a plan");
    assert_eq!(plan.form, SubagentForm::Background);

    let DispatchResult::Background(background) = result else {
        panic!("an available task runtime returns the background variant");
    };
    assert_eq!(background.agent_id, plan.agent_id);
    // 任务编号沿用子代理标识（= 子会话标识）：登记簿只换标识类型、不改值，界面因此不需要
    // “任务 → 子代理”对照表。
    assert_eq!(
        background.task_id.as_ref().map(|task_id| task_id.as_str()),
        Some(plan.agent_id.as_str())
    );
    assert_eq!(background.output_path, Some(PathBuf::from("task-1.out")));
    assert_eq!(background.description, "review");
    assert_eq!(background.task_prompt, "say hi");
    assert_eq!(background.result_owner, ResultOwner::Parent);

    // 一次登记：任务归到**父会话**名下（设计 §7.3 的口径纠正——旧端口把拥有者写成子会话，
    // 那样父级看不到自己的子代理任务、关闭父会话也清不掉它）。
    let registrations = harness.tasks.registrations();
    assert_eq!(registrations.len(), 1);
    assert_eq!(registrations[0].kind, TaskKind::LocalAgent);
    assert_eq!(registrations[0].description, "review");
    assert_eq!(registrations[0].root_session_id, caller.session_id);
    assert_eq!(registrations[0].owner_session_id, caller.session_id);
    assert_eq!(
        registrations[0].parent_session_id,
        Some(caller.session_id.clone())
    );
    assert!(
        registrations[0].counts_as_subagent,
        "a background subagent counts as a subagent"
    );
    assert!(
        registrations[0].tool_call.is_none(),
        "the dispatch plan carries no tool call identity yet"
    );

    // 输出位置来自登记回执，不再有第二次取输出的调用。
    assert_eq!(background.output_path, Some(PathBuf::from("task-1.out")));

    // 本层只负责受理：等待终态与结算由后台监控台账的监控任务承担，它的行为在
    // `subagent_lifecycle.rs` 里断言。这里不检查 `wait_calls`/`finishes`——监控任务可能已经在
    // 后台调度，用它们判断"本层有没有同步等待"会让用例随调度时机摆动。

    // 子会话与同步形态同参数；运行选项显式声明非交互。
    let created = harness.session.created_sessions();
    assert_eq!(created.len(), 1);
    assert_eq!(
        created[0].session_id,
        Some(SessionId::from(plan.agent_id.as_str()))
    );
    let requests = harness.runtime.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].session_id,
        SessionId::from(plan.agent_id.as_str())
    );
    assert_eq!(requests[0].steer, None);
    // 后台与同步同一口径：计划里的轮次上限写进本次 Run 的限额，交给 Runtime 的 Loop。
    assert_eq!(requests[0].limits.max_turns, plan.presenter.max_turns);
    assert_eq!(requests[0].prompt.text, "say hi");
    // 来源仍是统一的子代理来源，形态由 agent_kind 区分，后台能力写在工具策略里。
    assert_eq!(requests[0].agent_options.source, "subagent");
    assert_eq!(
        requests[0].agent_options.agent_kind,
        Some(AgentKind::Background)
    );
    assert_eq!(
        requests[0]
            .agent_options
            .presenter
            .tool_policy
            .as_ref()
            .and_then(|policy| policy.allow_background),
        Some(false)
    );
}

#[tokio::test]
async fn a_background_run_that_fails_to_start_settles_the_task_as_failed() {
    let harness = Harness::with_background(FakeTaskRuntime::available());
    harness.runtime.fail_run(AgentError::WorkerFaulted);

    let error = harness
        .dispatch_background(background_input(), caller())
        .await
        .expect_err("an unstartable run is a failure");
    assert_eq!(error.code(), "runtime");
    assert!(
        error.to_string().contains("agent.runtime.worker_faulted"),
        "the upstream code is preserved in the detail: {error}"
    );

    // 已登记的任务不能悬着：起步失败按 `Failed` 结算一次；摘要是固定分类加上游稳定码，
    // 父级在任务通知里因此能看出“没跑起来”以及是运行时哪一步拒绝的。
    let plan = harness.last_plan().expect("a dispatch produces a plan");
    let finishes = harness.tasks.finishes();
    assert_eq!(finishes.len(), 1, "the registered task is settled once");
    assert_eq!(finishes[0].0.task_id.as_str(), plan.agent_id.as_str());
    assert_eq!(finishes[0].1.status, TaskTerminalStatus::Failed);
    assert_eq!(
        finishes[0].1.summary.as_deref(),
        Some("start_failed: agent.runtime.worker_faulted")
    );
    assert!(finishes[0].1.usage.is_none());
    assert_eq!(harness.tasks.register_count(), 1);
}

#[tokio::test]
async fn a_registration_refused_after_the_availability_check_is_a_task_failure() {
    // 端口先报可用、登记时才反悔：降级会重走建会话并撞成 AlreadyExists，因此必须按真实失败报出。
    let harness = Harness::with_background(FakeTaskRuntime::available());
    harness.tasks.script_register_unavailable();

    let error = harness
        .dispatch_background(background_input(), caller())
        .await
        .expect_err("a refused registration is not a success");
    assert_eq!(
        error,
        SubagentError::Task {
            detail: "the task runtime refused a registration it had reported as available"
                .to_owned(),
            cause: Some("task.registration_refused".to_owned()),
        }
    );
    assert_eq!(error.code(), "task");

    // 恰好一次登记尝试：没有重试，也没有回退同步。
    assert_eq!(harness.tasks.register_attempts(), 1);
    assert_eq!(harness.tasks.register_count(), 0);
    // 没有第二次建会话——降级路径会再建一次，这里必须是 1 次。
    assert_eq!(harness.session.created_sessions().len(), 1);
    assert_eq!(
        harness.runtime.wait_calls(),
        0,
        "the refusal is not a degraded sync run"
    );
    assert!(
        harness.runtime.requests().is_empty(),
        "no run is submitted for a task that was never registered"
    );
    assert!(
        harness.tasks.finishes().is_empty(),
        "there is no task handle to settle"
    );
}

#[tokio::test]
async fn a_receipt_without_an_output_file_settles_the_registered_task_as_failed() {
    // 登记受理、回执却没有输出位置：后台结果必须有输出路径，因此同样按真实失败报出
    // （裁决 39），不降级、不重试。
    let harness = Harness::with_background(FakeTaskRuntime::available());
    harness.tasks.script_receipt_without_output();

    let error = harness
        .dispatch_background(background_input(), caller())
        .await
        .expect_err("a receipt without an output file is not a success");
    assert_eq!(
        error,
        SubagentError::Task {
            detail: "the task runtime registered a background task without an output file"
                .to_owned(),
            cause: Some("task.output_unavailable".to_owned()),
        }
    );
    assert_eq!(error.code(), "task");
    assert_eq!(harness.tasks.register_count(), 1);

    // 已登记的任务按起步失败结算，不会停在 Running。
    let finishes = harness.tasks.finishes();
    assert_eq!(finishes.len(), 1);
    assert_eq!(finishes[0].1.status, TaskTerminalStatus::Failed);
    assert_eq!(
        finishes[0].1.summary.as_deref(),
        Some("start_failed: task.output_unavailable")
    );
    assert!(
        harness.runtime.requests().is_empty(),
        "the run is never submitted"
    );
    assert_eq!(harness.runtime.wait_calls(), 0);
}

#[tokio::test]
async fn inherited_dispatch_is_refused_before_forking_a_session() {
    // 任务运行时不可用：拒绝发生在任何会话动作之前，哪怕分叉能力在场也不产生孤儿会话。
    let harness = Harness::with_background(FakeTaskRuntime::disabled());
    let error = harness
        .dispatch_inherited(inherit_input(), caller())
        .await
        .expect_err("inheritance needs the task runtime");
    assert_eq!(error, SubagentError::BackgroundUnavailable);
    assert!(
        harness.session.fork_calls().is_empty(),
        "the session is still never forked"
    );
    assert_eq!(harness.tasks.register_count(), 0);
}

#[tokio::test]
async fn inherited_dispatch_reports_the_fork_stub_error_without_falling_back() {
    let harness = Harness::with_background(FakeTaskRuntime::available());
    harness
        .session
        .script_fork_result(Err(ForkError::Persistence(
            "session forking is not implemented".to_owned(),
        )));

    let error = harness
        .dispatch_inherited(inherit_input(), caller())
        .await
        .expect_err("a fork failure is not a success");
    let SubagentError::Internal { detail } = error else {
        panic!("a fork persistence failure is a real failure, not a capability gap");
    };
    assert!(
        detail.contains("session forking is not implemented"),
        "the upstream reason is preserved in the detail: {detail}"
    );
    assert_eq!(
        harness
            .session
            .fork_calls()
            .into_iter()
            .map(|(session, _)| session)
            .collect::<Vec<_>>(),
        vec![caller().session_id],
        "the caller's session is the fork source"
    );
    assert!(
        harness.session.created_sessions().is_empty(),
        "no regular session is created"
    );
    assert_eq!(harness.tasks.register_count(), 0, "no task is registered");
}

#[tokio::test]
async fn an_unsupported_fork_is_reported_as_a_capability_gap() {
    // trait 缺省实现（宿主没有分叉能力）是能力缺口：与任务运行时缺席同一类信号，不登记任务。
    let harness = Harness::with_background(FakeTaskRuntime::available());
    harness
        .session
        .script_fork_result(Err(ForkError::Unsupported));

    let error = harness
        .dispatch_inherited(inherit_input(), caller())
        .await
        .expect_err("an unsupported fork is not a success");
    assert_eq!(error, SubagentError::BackgroundUnavailable);
    assert_eq!(harness.session.fork_calls().len(), 1);
    assert_eq!(harness.tasks.register_count(), 0);
    assert!(harness.runtime.requests().is_empty());
}

#[tokio::test]
async fn a_registration_refused_after_the_fork_is_a_task_failure_that_names_the_orphan() {
    // 分叉能力在场，登记却反悔：不回退同步（分叉已经发生），按真实失败报出，并明说孤儿。
    let harness = Harness::with_background(FakeTaskRuntime::available());
    harness.tasks.script_register_unavailable();

    let error = harness
        .dispatch_inherited(inherit_input(), caller())
        .await
        .expect_err("a refused registration is not a success");
    assert_eq!(
        error,
        SubagentError::Task {
            detail: "the task runtime refused a registration it had reported as available after the session was forked; the forked child session is left behind".to_owned(),
            cause: Some("task.registration_refused".to_owned()),
        }
    );
    assert_eq!(error.code(), "task");

    // 分叉先发生，登记只尝试一次；没有普通会话，也没有提交运行。
    assert_eq!(
        harness
            .session
            .fork_calls()
            .into_iter()
            .map(|(session, _)| session)
            .collect::<Vec<_>>(),
        vec![caller().session_id],
        "the fork happened before the refusal"
    );
    assert_eq!(harness.tasks.register_attempts(), 1);
    assert_eq!(harness.tasks.register_count(), 0);
    assert!(
        harness.session.created_sessions().is_empty(),
        "the inherited form never creates a regular session"
    );
    assert!(harness.runtime.requests().is_empty());
    assert_eq!(harness.runtime.wait_calls(), 0);
    assert!(harness.tasks.finishes().is_empty());
}

#[tokio::test]
async fn an_inherited_dispatch_runs_on_the_forked_session_in_the_background() {
    let harness = Harness::with_background(FakeTaskRuntime::available());
    let caller = caller();
    let result = harness
        .dispatch_inherited(inherit_input(), caller.clone())
        .await
        .expect("the fake session forks the parent");
    let plan = harness.last_plan().expect("a dispatch produces a plan");
    assert_eq!(plan.form, SubagentForm::InheritFork);

    let DispatchResult::Inherited(inherited) = result else {
        panic!("an inherited dispatch returns the inherited variant");
    };
    assert_eq!(inherited.agent_id, AgentId::from("forked-session"));
    // 任务编号沿用分叉出来的子代理标识：与后台形态同一口径。
    assert_eq!(
        inherited.task_id.as_ref().map(|task_id| task_id.as_str()),
        Some("forked-session")
    );
    assert_eq!(
        inherited.workspace_path, None,
        "worktree isolation is out of scope for this form"
    );
    assert_eq!(inherited.workspace_branch, None);

    // 没有普通会话：子会话由分叉产生，分叉请求是 clone 形态且 `agent_id` 刻意留空。
    assert!(harness.session.created_sessions().is_empty());
    assert_eq!(
        harness.session.fork_calls(),
        vec![(
            caller.session_id.clone(),
            ForkOptions {
                mode: ForkMode::Clone,
                agent_id: Some(plan.agent_id.to_string()),
                at_anchor: None,
                custom_title: None,
                full: None,
                disable_persistence: false,
            },
        )]
    );

    // 运行落在分叉出来的会话上，身份取新会话标识，父代理仍是调用方。
    let requests = harness.runtime.requests();
    assert_eq!(requests.len(), 1);
    let sent = &requests[0];
    assert_eq!(sent.session_id, SessionId::from("forked-session"));
    assert_eq!(sent.agent_options.agent_id.as_str(), "forked-session");
    assert_eq!(
        sent.agent_options
            .parent_agent_id
            .as_ref()
            .map(|id| id.as_str()),
        Some(caller.agent_id.as_str())
    );
    assert_eq!(sent.agent_options.agent_name, plan.definition_name);
    assert_eq!(sent.prompt.text, "say hi");
    // 继承型走后台的提交路径，轮次上限同样随 `limits` 交给 Runtime。
    assert_eq!(sent.limits.max_turns, plan.presenter.max_turns);
    // 继承型 fork 有独立的派发形态，与后台形态区分开，同样关闭后台能力。
    assert_eq!(sent.agent_options.source, "subagent");
    assert_eq!(sent.agent_options.agent_kind, Some(AgentKind::InheritFork));
    assert_eq!(
        sent.agent_options
            .presenter
            .tool_policy
            .as_ref()
            .and_then(|policy| policy.allow_background),
        Some(false)
    );

    // 受理即返回：等待终态的是后台监控台账的监控任务，不是本层（见 `subagent_lifecycle.rs`）。
    // 这里不断言 `wait_calls`/`finishes`——监控任务可能已经在后台调度。

    // 任务登记与后台形态同形，**不是**分叉出来的子会话：归属字段一致取父会话（设计 §7.3）。
    let registrations = harness.tasks.registrations();
    assert_eq!(registrations.len(), 1);
    assert_eq!(registrations[0].owner_session_id, caller.session_id);
    assert_eq!(
        registrations[0].root_session_id, caller.session_id,
        "the root session stays the user-facing parent session"
    );
    assert_eq!(
        registrations[0].parent_session_id,
        Some(caller.session_id.clone())
    );
    assert_ne!(
        registrations[0].owner_session_id,
        SessionId::from("forked-session"),
        "the forked child session is never the registry owner"
    );
}

#[tokio::test]
async fn an_inherited_dispatch_records_the_submission_it_was_accepted_with() {
    // 继承型在受理后立即返回，但提交标识必须已经落进台账：列表/查询与续命都靠它对齐运行时里
    // 的这次提交（契约的 `SubagentTask::submission_id`）。
    let harness = Harness::with_background(FakeTaskRuntime::available());
    let subagent = harness.coordinator();
    let DispatchResult::Inherited(inherited) = subagent
        .dispatch(inherit_input(), caller())
        .await
        .expect("the fake session forks the parent")
    else {
        panic!("an inherited dispatch returns the inherited variant");
    };

    let listed = harness
        .results()
        .list(&caller().session_id)
        .await
        .expect("a list of the parent session");
    assert_eq!(listed.len(), 1);
    // 记录键就是 `Agent` 工具返回的子代理标识（契约要求它等于分叉出来的子会话）；只有一个
    // 记录，没有留下分叉前铸造的计划标识。
    assert_eq!(
        listed[0].agent_id, inherited.agent_id,
        "the forked session is the key of the single dispatch record"
    );
    let submission_id = listed[0]
        .submission_id
        .as_deref()
        .expect("the accepted submission is recorded in the ledger");
    assert!(
        !submission_id.is_empty(),
        "the recorded submission id is not empty"
    );
}

#[tokio::test]
async fn a_silent_fork_runs_on_the_forked_session_without_persistent_traces() {
    let harness = Harness::with_background(FakeTaskRuntime::available());
    let caller = caller();
    let subagent = harness.coordinator();
    let result = subagent
        .dispatch(silent_fork_input(), caller.clone())
        .await
        .expect("the fake session forks the parent");

    // 静默不是独立结果变体：继承型仍是 `Inherited`，只是没有任务编号。
    let DispatchResult::Inherited(inherited) = result else {
        panic!("a silent fork is still an inherited fork");
    };
    assert_eq!(inherited.agent_id, AgentId::from("forked-session"));
    assert!(
        inherited.task_id.is_none(),
        "a silent fork registers no task, so it has no task id"
    );

    // 分叉请求：clone 形态、不落盘；子代理标识即分叉出来的会话标识。
    let forks = harness.session.fork_calls();
    assert_eq!(forks.len(), 1);
    assert_eq!(forks[0].0, caller.session_id);
    assert!(forks[0].1.agent_id.is_some());
    assert!(
        forks[0].1.disable_persistence,
        "a silent fork keeps its child session in memory"
    );

    // 运行落在分叉出来的会话上，工具面关闭后台能力。
    let requests = harness.runtime.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].session_id, SessionId::from("forked-session"));
    assert_eq!(
        requests[0].agent_options.agent_kind,
        Some(AgentKind::InheritFork)
    );
    assert_eq!(
        requests[0]
            .agent_options
            .presenter
            .tool_policy
            .as_ref()
            .and_then(|policy| policy.allow_background),
        Some(false)
    );
    // 静默 fork 也走同一条提交路径：定义里的 `maxTurns: 7` 不会被静默丢掉。
    assert_eq!(requests[0].limits.max_turns, Some(7));

    // 持久化副作用一个都不发生：没有任务登记、没有 meta 文件、列表看不到。
    assert!(harness.tasks.registrations().is_empty());
    let meta = harness
        .metadata_root()
        .join(caller.session_id.as_str())
        .join("subagents")
        .join("agent-forked-session.meta.json");
    assert!(!meta.exists(), "a silent fork writes no metadata file");
    let listed = subagent
        .list_subagents(&caller.session_id)
        .await
        .expect("a list of the parent session");
    assert!(
        listed.is_empty(),
        "a silent fork is filtered out of the list"
    );

    // 内存记录仍可按标识读取，提交标识已经写回。
    let record = harness
        .results()
        .record(&caller.session_id, &inherited.agent_id)
        .await
        .expect("the in-memory record exists");
    assert!(record.submission_id.is_some());

    // 一套接口拿结果：wait_subagents 等到终态与摘要。
    let results = subagent
        .wait_subagents(
            &caller.session_id,
            std::slice::from_ref(&inherited.agent_id),
            Some(Duration::from_secs(2)),
        )
        .await
        .expect("the silent fork can be awaited");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].status, SubagentStatus::Completed);
    assert_eq!(results[0].summary.as_deref(), Some("done"));
    assert!(results[0].task_id.is_none());
}

#[tokio::test]
async fn a_silent_fork_can_be_terminated_through_the_same_entry() {
    let harness = Harness::with_background(FakeTaskRuntime::available());
    harness.runtime.hold_waits();
    let caller = caller();
    let subagent = harness.coordinator();
    let DispatchResult::Inherited(inherited) = subagent
        .dispatch(silent_fork_input(), caller.clone())
        .await
        .expect("the fake session forks the parent")
    else {
        panic!("a silent fork is still an inherited fork");
    };

    let terminated = subagent
        .terminate(&caller, &inherited.agent_id)
        .await
        .expect("the silent fork can be terminated");
    assert_eq!(terminated.status, SubagentStatus::Terminated);
    assert!(terminated.aborted, "the active run is aborted");
    assert_eq!(
        harness.runtime.aborts(),
        vec![SessionId::from("forked-session")]
    );
}

#[tokio::test]
async fn a_child_session_inherits_the_parent_sessions_current_working_directory() {
    // 问题 #92：派发请求不带目录时，子会话必须落在父会话**当前**的工作目录里。原样把 `None`
    // 交给会话服务会退到服务进程的工作目录——TUI 共用的服务进程在它自己的数据目录里运行，
    // 子代理因此会在另一个代码仓里工作，打开子代理转录时父会话的目录断言也对不上子会话。
    let harness = Harness::new();
    harness
        .session
        .script_parent_cwd("C:/projects/parent-session");

    harness
        .dispatch_sync(input("say hi"), caller())
        .await
        .expect("the fake runtime completes the run");

    let created = harness.session.created_sessions();
    assert_eq!(created.len(), 1);
    assert_eq!(
        created[0].cwd,
        Some(PathBuf::from("C:/projects/parent-session")),
        "the child session starts in the parent session's current directory"
    );
}

#[tokio::test]
async fn an_explicitly_requested_working_directory_wins_over_the_parent_sessions() {
    // 内部调用方可以显式指定目录（隔离派发也走这条通道）：计划的 `cwd` 优先于父会话目录。
    let harness = Harness::new();
    harness
        .session
        .script_parent_cwd("C:/projects/parent-session");
    let mut request = input("say hi");
    request.cwd = Some(PathBuf::from("C:/projects/isolation-worktree"));

    harness
        .dispatch_sync(request, caller())
        .await
        .expect("the fake runtime completes the run");

    let created = harness.session.created_sessions();
    assert_eq!(created.len(), 1);
    assert_eq!(
        created[0].cwd,
        Some(PathBuf::from("C:/projects/isolation-worktree")),
        "an explicitly requested directory is never replaced"
    );
}

#[tokio::test]
async fn a_silent_sync_dispatch_is_rejected_before_creating_a_session() {
    // Sync 不支持静默：未给运行方式且定义未声明后台（最终落成同步）的静默请求直接拒绝，
    // 不建会话、不写元数据、不登记任务、也不占门控槽位。
    let harness = Harness::new();
    let caller = caller();
    let subagent = harness.coordinator();
    for (input, what) in [
        (silent_input(), "default run mode resolves to sync"),
        (
            DispatchInput {
                run_mode: Some(RunMode::Sync),
                ..silent_input()
            },
            "explicit sync request",
        ),
    ] {
        let error = subagent
            .dispatch(input, caller.clone())
            .await
            .expect_err(what);
        assert_eq!(error.code(), "silent_requires_async", "{what}");
    }

    assert!(
        harness.session.created_sessions().is_empty(),
        "a rejected silent sync dispatch creates no session"
    );
    assert!(
        harness.tasks.registrations().is_empty(),
        "a rejected silent sync dispatch registers no foreground task"
    );
    assert!(
        harness
            .results()
            .list(&caller.session_id)
            .await
            .expect("a list of the parent session")
            .is_empty(),
        "a rejected silent sync dispatch records nothing"
    );
    let metadata_root = harness.metadata_root().join(caller.session_id.as_str());
    assert!(
        !metadata_root.join("subagents").exists(),
        "a rejected silent sync dispatch writes no metadata or ledger"
    );
}

#[tokio::test]
async fn a_silent_background_dispatch_keeps_its_form_without_the_task_runtime() {
    // 任务运行时不可用时，非静默后台会降级同步；静默后台不登记任务，因此保留后台形态。
    let harness = Harness::with_background(FakeTaskRuntime::disabled());
    let caller = caller();
    let subagent = harness.coordinator();
    let result = subagent
        .dispatch(silent_background_input(), caller.clone())
        .await
        .expect("a silent background dispatch is accepted without the task runtime");

    let DispatchResult::Background(background) = result else {
        panic!("a silent background request is not downgraded to sync");
    };
    assert!(background.task_id.is_none(), "no task is registered");
    assert!(
        background.output_path.is_none(),
        "no output file is created"
    );
    assert!(
        harness.tasks.registrations().is_empty(),
        "a silent background dispatch registers no task"
    );

    // 运行落在新建的子会话上，形态仍是后台；轮次预算照常写入本次 Run。
    let requests = harness.runtime.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].session_id,
        SessionId::from(background.agent_id.as_str())
    );
    assert_eq!(
        requests[0].agent_options.agent_kind,
        Some(AgentKind::Background)
    );
    assert_eq!(requests[0].limits.max_turns, Some(7));

    let results = subagent
        .wait_subagents(
            &caller.session_id,
            std::slice::from_ref(&background.agent_id),
            Some(Duration::from_secs(2)),
        )
        .await
        .expect("the silent background run can be awaited");
    assert_eq!(results[0].status, SubagentStatus::Completed);
    assert_eq!(results[0].summary.as_deref(), Some("done"));
}

#[tokio::test]
async fn the_caller_extra_values_reach_the_run_options() {
    // `DispatchInput.extra` 是调用方自定义的扩展位：派发层不解释，执行层原样交给运行时。
    let harness = Harness::with_background(FakeTaskRuntime::available());
    let mut input = background_input();
    let mut extra = agent_runtime_contracts::execution_and_scheduling::AgentExtras::new();
    extra.insert(
        "caller".to_owned(),
        serde_json::json!({ "workflow": "review" }),
    );
    input.extra = Some(extra);
    input.silent = Some(true);
    harness
        .dispatch_background(input, caller())
        .await
        .expect("the fake runtime accepts the guarded input");

    let requests = harness.runtime.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].agent_options.extras["caller"]["workflow"],
        serde_json::json!("review")
    );
}

/// 等隔离工作副本出现收尾记录；最多两秒，超时即判定用例失败而不是继续等。
async fn released(workspace: &FakeWorkspace) -> Vec<SessionId> {
    for _ in 0..200 {
        let releases = workspace.releases();
        if !releases.is_empty() {
            return releases;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the isolation worktree was never released");
}

#[tokio::test]
async fn a_sync_dispatch_with_isolation_provisions_and_releases_a_worktree() {
    // 同步形态也真的隔离：子会话建好之后建副本，运行收场（这里是完成）后立刻收尾。
    let workspace = FakeWorkspace::available();
    let harness = Harness::with_workspace(false, FakeTaskRuntime::disabled(), workspace.clone());
    let mut request = input("say hi");
    request.isolation = Some(IsolationMode::Worktree);

    harness
        .dispatch_sync(request, caller())
        .await
        .expect("the fake runtime completes the run");
    let plan = harness.last_plan().expect("a dispatch produces a plan");
    let child = SessionId::from(plan.agent_id.as_str());

    assert_eq!(
        workspace.creations(),
        vec![child.clone()],
        "the worktree is created for the child session"
    );
    assert_eq!(
        workspace.releases(),
        vec![child.clone()],
        "the sync form releases its worktree before returning"
    );

    // 元数据里的路径是这次运行的真实副本：同步结果没有工作区字段，父级按元数据查找。
    let metadata = harness
        .metadata()
        .read_metadata(&SubagentMetadataLocation {
            parent_session_id: plan.parent_session_id.clone(),
            agent_id: plan.agent_id.clone(),
        })
        .await
        .expect("the metadata is readable")
        .expect("the sync dispatch persists the metadata");
    assert!(
        metadata.worktree_path.is_some(),
        "the isolation path is recorded in the metadata"
    );
}

#[tokio::test]
async fn a_failed_sync_run_still_releases_its_worktree() {
    // 运行失败也要收尾：副本没有被交付，不能留在盘上无人认领。
    let workspace = FakeWorkspace::available();
    let harness = Harness::with_workspace(false, FakeTaskRuntime::disabled(), workspace.clone());
    harness.runtime.script_run_outcome(
        LoopOutcome::Failed,
        Some(""),
        vec![LoopError {
            turn_id: None,
            phase: ErrorPhase::ModelRequest,
            reason: LoopErrorReason::HandlerFailed,
            message: "the model request failed".to_owned(),
            retryable: false,
        }],
        default_usage(),
    );
    let mut request = input("say hi");
    request.isolation = Some(IsolationMode::Worktree);

    harness
        .dispatch_sync(request, caller())
        .await
        .expect_err("a failed run is not a success");
    let plan = harness.last_plan().expect("a dispatch produces a plan");
    assert_eq!(
        workspace.releases(),
        vec![SessionId::from(plan.agent_id.as_str())],
        "the failed sync run still releases its worktree"
    );
}

#[tokio::test]
async fn a_background_dispatch_provisions_a_worktree_and_releases_it_on_settle() {
    // 后台形态：受理即返回，副本的收尾交给后台监控台账，运行收场时才发生。
    let workspace = FakeWorkspace::available();
    let harness = Harness::with_workspace(true, FakeTaskRuntime::available(), workspace.clone());
    let mut request = background_input();
    request.isolation = Some(IsolationMode::Worktree);

    harness
        .dispatch_background(request, caller())
        .await
        .expect("the fake runtime accepts the background run");
    let plan = harness.last_plan().expect("a dispatch produces a plan");
    let child = SessionId::from(plan.agent_id.as_str());

    assert_eq!(workspace.creations(), vec![child.clone()]);
    assert_eq!(
        released(&workspace).await,
        vec![child],
        "the background run releases its worktree once the run settles"
    );
    assert_eq!(
        harness.tasks.finishes().len(),
        1,
        "the task is settled exactly once"
    );
}

#[tokio::test]
async fn a_background_isolation_creation_failure_stops_before_the_run_starts() {
    // 建立副本失败：按派发失败报出，不提交运行、不登记任务。
    let workspace = FakeWorkspace::available();
    workspace.script_create_failure();
    let harness = Harness::with_workspace(true, FakeTaskRuntime::available(), workspace);
    let mut request = background_input();
    request.isolation = Some(IsolationMode::Worktree);

    let error = harness
        .dispatch_background(request, caller())
        .await
        .expect_err("a failed worktree creation fails the dispatch");
    assert!(matches!(error, SubagentError::Internal { .. }));
    assert!(
        harness.runtime.requests().is_empty(),
        "no run is submitted without a worktree"
    );
    assert_eq!(
        harness.tasks.register_attempts(),
        0,
        "no task is registered for a run that never started"
    );
}

/// 进程级日志缓冲：生命周期日志的断言在这里读取。
///
/// 不用线程局部的 `set_default`：`tracing` 的 callsite 兴趣缓存是进程级的，同一测试二进制里
/// 其他用例并行安装又卸下订阅者时，本用例的 callsite 可能被判定成“无人感兴趣”，事件整条
/// 丢失（实测并行下约 10% 概率缺行、串行 100% 稳定）。改为进程级订阅者常驻，事件不再依赖
/// 时序；断言只认本模块独有的固定正文，别的用例不会产生同样的消息。
static LOG_BUFFER: std::sync::OnceLock<std::sync::Arc<std::sync::Mutex<Vec<u8>>>> =
    std::sync::OnceLock::new();

/// 安装（或复用）进程级订阅者，返回缓冲与当前已写入的字节数。
fn capture_logs() -> (std::sync::Arc<std::sync::Mutex<Vec<u8>>>, usize) {
    let buffer = LOG_BUFFER
        .get_or_init(|| {
            let buffer = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let writer = std::sync::Arc::clone(&buffer);
            let _ = tracing::subscriber::set_global_default(
                tracing_subscriber::fmt()
                    .with_writer(move || Sink(std::sync::Arc::clone(&writer)))
                    .finish(),
            );
            tracing::callsite::rebuild_interest_cache();
            buffer
        })
        .clone();
    let offset = buffer.lock().unwrap().len();
    (buffer, offset)
}

/// 把进程级缓冲里自 `offset` 起写入的内容读成文本。
fn captured_since(buffer: &std::sync::Mutex<Vec<u8>>, offset: usize) -> String {
    let bytes = buffer.lock().unwrap();
    String::from_utf8_lossy(&bytes[offset..]).into_owned()
}

/// 写入进程级缓冲的 writer。
struct Sink(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Sink {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// 生命周期日志：协调器受理与收场各记一条 INFO，且都落在子代理模块的专属 target 上。
///
/// 日志经真实协调器（定义解析 → 门控 → 执行 → 结算）发出，替身上游不变；断言只看
/// 发射了哪几条固定正文与 target，不断言格式细节。
#[tokio::test]
async fn dispatch_lifecycle_logs_acceptance_and_terminal_events() {
    let harness = Harness::new();
    let subagent = harness.coordinator();
    let (buffer, offset) = capture_logs();

    subagent
        .dispatch(input_for(Some("reviewer"), "one"), caller())
        .await
        .expect("the fake runtime completes the run");

    let text = captured_since(&buffer, offset);
    assert!(
        text.contains("the subagent dispatch was accepted"),
        "the acceptance line is emitted: {text}"
    );
    assert!(
        text.contains("the subagent dispatch finished"),
        "the terminal line is emitted: {text}"
    );
    assert!(
        text.contains("codeagent_agent_subagent"),
        "the subagent target is used: {text}"
    );
}

/// 拒绝日志：目录里没有的定义在计划铸造之前被拒，只记录调用方会话与稳定错误码。
#[tokio::test]
async fn a_rejected_dispatch_logs_the_rejection() {
    let harness = Harness::new();
    let subagent = harness.coordinator();
    let (buffer, offset) = capture_logs();

    let outcome = subagent
        .dispatch(
            input_for(
                Some("private-missing-definition"),
                "private-dispatch-prompt",
            ),
            caller(),
        )
        .await;
    let error = outcome.err().expect("an unknown agent type is rejected");

    let text = captured_since(&buffer, offset);
    let line = text
        .lines()
        .find(|line| {
            line.contains("the subagent dispatch was rejected") && line.contains(error.code())
        })
        .expect("the rejection carries the stable error code");
    assert!(line.contains("caller_session"));
    assert!(!text.contains("private-missing-definition"));
    assert!(!text.contains("private-dispatch-prompt"));
}
