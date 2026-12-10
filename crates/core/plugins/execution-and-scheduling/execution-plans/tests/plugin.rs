//! 插件生命周期：在真实 Cordis 运行时上挂载与卸载，并检验装配方拒绝跨 L2 的组件。
//!
//! `ExecutionPlansPlugin` 需要会话元数据服务，所以每次挂载之前都先发布它的替身。

#[path = "support/mod.rs"]
mod support;

use agent_runtime_contracts::execution_and_scheduling::{InputOrigin, LoopOutcome};
use codeagent_plugin_execution_plans::goal::service::GoalServiceHandle;
use codeagent_plugin_execution_plans::goal::state::GoalStatus;
use codeagent_plugin_execution_plans::{ExecutionPlansPlugin, Factory};
use context_management_contracts::session::service::SessionMetaService;
use cordis_plugin_sdk::{FiberState, InjectSpec, Plugin, PluginRunContext, Runtime, Service};
use std::{convert::Infallible, io};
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

/// 一个只有 token 数的 Turn 用量。
fn usage(tokens: u64) -> agent_runtime_contracts::execution_and_scheduling::UsageSummary {
    agent_runtime_contracts::execution_and_scheduling::UsageSummary {
        prompt_tokens: tokens,
        ..Default::default()
    }
}
