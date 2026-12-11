//! 插件生命周期：在真实 Cordis 运行时上挂载与卸载，并检验装配方拒绝跨 L2 的组件。
//!
//! `ExecutionPlansPlugin` 需要会话元数据服务，所以每次挂载之前都先发布它的替身。

#[path = "support/mod.rs"]
mod support;

use std::sync::{Arc, Mutex};
use std::{convert::Infallible, io};

use agent_runtime_contracts::execution_and_scheduling::{InputOrigin, LoopOutcome};
use codeagent_plugin_execution_plans::goal::service::GoalServiceHandle;
use codeagent_plugin_execution_plans::goal::state::GoalStatus;
use codeagent_plugin_execution_plans::goal::tools::GET_GOAL_TOOL;
use codeagent_plugin_execution_plans::{ExecutionPlansPlugin, Factory};
use context_management_contracts::DecisionAction;
use context_management_contracts::context::context::events::{
    PreContextDecision, PreContextPayload,
};
use context_management_contracts::context::service::context::events::ContextPreContextEvent;
use context_management_contracts::pending_deps::QuerySource;
use context_management_contracts::session::service::SessionMetaService;
use cordis_plugin_sdk::{
    CallbackError, FiberState, InjectSpec, Listener, Plugin, PluginRunContext, Runtime, Service,
};
use core_contracts::ModelRef;
use model_access_contracts::inference::ToolSchema;
use support::{FakeSessionMeta, ProvidesSessionMeta, meta_service, sample_goal};

/// 归属另一个逻辑插件的 Cordis 组件；任何生命周期方法被调用都说明顺序错了。
struct Foreign;

impl Plugin for Foreign {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.foreign.component"
    }

    fn prepare(&self, _: ()) -> Result<(), Infallible> {
        panic!("foreign component must not be prepared")
    }

    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, _: PluginRunContext, _: &()) -> Result<(), io::Error> {
        panic!("foreign component must not be applied")
    }
}

/// 起一个已经发布会话元数据服务替身的宿主。宿主必须在测试期间保持存活。
async fn host_with_session_meta(meta: FakeSessionMeta) -> Runtime {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    runtime
        .context()
        .plugin(ProvidesSessionMeta(meta_service(meta)), ())
        .await
        .expect("the fake session metadata is published");
    runtime
}

#[tokio::test]
async fn the_plugin_mounts_and_unmounts_on_a_real_runtime() {
    let runtime = host_with_session_meta(FakeSessionMeta::new()).await;
    let activation = Factory
        .activate(&runtime.context(), ExecutionPlansPlugin, ())
        .await
        .expect("the plugin is mounted");

    // `activate` 等到组件就绪才返回：此时它应当处于活动状态，而不是停在等待依赖上。
    assert_eq!(
        activation.fiber().state().state,
        FiberState::Active,
        "a plugin whose dependency is published reaches the active state"
    );

    let report = activation
        .deactivate()
        .await
        .expect("the plugin is unmounted");
    assert!(
        report.cleanup_failures.is_empty(),
        "unmounting leaves nothing behind to clean up"
    );
    assert_eq!(report.final_snapshot.state, FiberState::Disposed);
}

#[tokio::test]
async fn the_factory_rejects_a_component_from_another_logical_owner() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let error = Factory
        .activate(&runtime.context(), Foreign, ())
        .await
        .err()
        .expect("a component from another logical plugin is rejected");
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}

#[test]
fn the_plugin_requires_the_session_metadata_service() {
    let entries = ExecutionPlansPlugin.inject(&()).entries();
    assert_eq!(entries.len(), 1, "the only upstream service is {entries:?}");
    assert_eq!(entries[0].name, SessionMetaService::NAME);
    assert!(
        entries[0].required,
        "goal cannot work without the session metadata"
    );
}

/// 插件挂载之后做了三件事：发布 goal 的业务接口，登记 Turn 用量核算，登记续推询问。
///
/// 第三个监听器（工具可见性）由 [`the_plugin_registers_the_visibility_listener`] 覆盖。
#[tokio::test]
async fn the_plugin_publishes_the_goal_service_and_registers_both_listeners() {
    let meta = FakeSessionMeta::new();
    meta.insert(
        "goal",
        "thread_goal",
        serde_json::to_value(sample_goal()).expect("a goal serializes"),
    );
    let runtime = host_with_session_meta(meta.clone()).await;
    let activation = Factory
        .activate(&runtime.context(), ExecutionPlansPlugin, ())
        .await
        .expect("the plugin is mounted");

    // 1. 发布的服务：挂载之后按名字能在宿主的服务目录里找到。调用按约定经过 `call_async`。
    let context = support::capture_context(&runtime).await;
    let service = runtime
        .context()
        .lease::<GoalServiceHandle>()
        .expect("the goal service is published under its name");
    let status = service
        .call_async(|service| async move {
            service
                .get(&"s".into())
                .await
                .expect("the goal is readable")
                .map(|goal| goal.status)
        })
        .await;
    assert_eq!(status, Some(GoalStatus::Active));

    // 2. Turn 用量核算：插件登记的监听器把这一轮的用量累加到目标上。
    support::publish_after_turn_end(&context, usage(10)).await;
    let tokens = service
        .call_async(|service| async move {
            service
                .get(&"s".into())
                .await
                .expect("the goal is readable")
                .map(|goal| goal.tokens_used)
        })
        .await;
    assert_eq!(
        tokens,
        Some(10),
        "the turn accounting listener is registered"
    );

    // 3. 续推询问：插件登记的监听器读目标并答复。询问的输入来源是用户，目标在进行中，
    //    所以答复是续推。
    let decided = support::publish_continuation(
        &context,
        support::input(LoopOutcome::Completed, InputOrigin::User, false),
    )
    .await;
    assert!(
        matches!(
            decided,
            agent_runtime_contracts::services::execution_and_scheduling::events::RunContinuation::Continue { .. }
        ),
        "the continuation listener answers an inquiry for an active goal: {decided:?}"
    );
    assert_eq!(
        meta.writes(),
        1,
        "the usage before the inquiry is saved with the continuation"
    );

    // 退役会等到这个提供方的所有租约都释放：先放开测试自己持有的租约和上下文。
    drop(service);
    drop(context);
    tokio::time::timeout(std::time::Duration::from_secs(5), activation.deactivate())
        .await
        .expect("the plugin is unmounted")
        .expect("the plugin is unmounted");
}

/// 插件挂载之后登记了工具可见性的监听器：子代理会话的 `pre/context` 载荷到达下游时，两个目标工具
/// 已经不在工具名单里；交互式会话里它们仍在。
#[tokio::test]
async fn the_plugin_registers_the_visibility_listener() {
    let runtime = host_with_session_meta(FakeSessionMeta::new()).await;
    let activation = Factory
        .activate(&runtime.context(), ExecutionPlansPlugin, ())
        .await
        .expect("the plugin is mounted");

    // 与 session-management 的分发方式相同：按 waterfall 发布，链尾给出不带覆盖项的 `Final`。
    // 这里只登记观察工具名单的下游监听器；goal 的 mapper 由被测插件的装配登记。
    let context = support::capture_context(&runtime).await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let recorder = Arc::clone(&seen);
    let _observer = context
        .on(Listener::<ContextPreContextEvent>::around(
            move |_, payload, next| {
                let recorder = Arc::clone(&recorder);
                Box::pin(async move {
                    *recorder.lock().expect("the seen tool list is writable") =
                        payload.tools.iter().map(|tool| tool.name.clone()).collect();
                    next.run(payload).await
                })
            },
        ))
        .expect("the downstream observer is registered");
    for (query_source, expected) in [
        ("subagent", &["Read"][..]),
        ("main", &["Read", "get_goal"][..]),
    ] {
        let payload = PreContextPayload {
            session_id: "s".into(),
            model: ModelRef {
                provider_id: None,
                model_id: "model-x".into(),
            },
            query_source: QuerySource(query_source.into()),
            messages: Vec::new(),
            tools: vec![tool_schema("Read"), tool_schema(GET_GOAL_TOOL)],
        };
        context
            .waterfall::<ContextPreContextEvent, _, _>(payload, |_| async move {
                Ok::<_, CallbackError>(passthrough())
            })
            .await
            .expect("the pre/context event is dispatched");
        assert_eq!(
            seen.lock().expect("the seen tool list is readable").clone(),
            expected,
            "the tool list a downstream listener sees when query_source is {query_source}"
        );
    }

    // 退役会等到这个提供方的所有租约都释放：先放开测试自己持有的上下文。
    drop(_observer);
    drop(context);
    let report = tokio::time::timeout(std::time::Duration::from_secs(5), activation.deactivate())
        .await
        .expect("the plugin is unmounted")
        .expect("the plugin is unmounted");
    assert!(
        report.cleanup_failures.is_empty(),
        "unmounting withdraws the visibility listener without cleanup failures"
    );
}

/// 一个只有名字有意义的工具 schema。
fn tool_schema(name: &str) -> ToolSchema {
    ToolSchema {
        name: name.into(),
        description: None,
        input_schema: serde_json::json!({"type": "object"}),
        cache_control: None,
        allowed_callers: None,
        defer_loading: None,
        eager_input_streaming: None,
        strict: None,
    }
}

/// 不带覆盖项的 `Final` 决策：应用之后请求不变。
fn passthrough() -> PreContextDecision {
    PreContextDecision {
        action: DecisionAction::Final,
        system_message_edits: Vec::new(),
        additional_attachments: Vec::new(),
        tools_override: None,
    }
}

/// 一个只有 token 数的 Turn 用量。
fn usage(tokens: u64) -> agent_runtime_contracts::execution_and_scheduling::UsageSummary {
    agent_runtime_contracts::execution_and_scheduling::UsageSummary {
        prompt_tokens: tokens,
        ..Default::default()
    }
}
