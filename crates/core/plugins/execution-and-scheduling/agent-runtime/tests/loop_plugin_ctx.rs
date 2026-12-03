//! 验证 Loop 句柄携带工厂注入的宿主上下文，以及未注入时的缺省行为。

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::{LoopFactory, LoopHandle};
use codeagent_plugin_agent_runtime::DefaultLoopFactory;
use cordis_plugin_sdk::{InjectSpec, PluginRunContext, Runtime, sdk::FunctionPlugin};
use core_contracts::CancellationToken;
use std::{convert::Infallible, sync::Mutex};

fn input() -> LoopInput {
    LoopInput {
        runtime_id: "rt".into(),
        session_id: "s".into(),
        agent_instance_id: "a".into(),
        submission_id: "sub".into(),
        run_id: "r".into(),
        agent_context: Default::default(),
        prompt: Prompt::text("hello"),
        cancellation: CancellationToken::new(),
    }
}

/// 挂载一个空插件，返回它的宿主上下文和用于退役的 Fiber 句柄。
async fn host_context() -> (Runtime, PluginRunContext, cordis_plugin_sdk::FiberHandle) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let (send, receive) = tokio::sync::oneshot::channel();
    let send = Mutex::new(Some(send));
    let fiber = context
        .plugin(
            FunctionPlugin::new(
                "test.loop-plugin-ctx",
                move |run: PluginRunContext, _: std::sync::Arc<()>| {
                    let _ = send.lock().unwrap().take().unwrap().send(run);
                    async { Ok::<_, Infallible>(()) }
                },
            )
            .inject(InjectSpec::none()),
            (),
        )
        .await
        .unwrap();
    (runtime, receive.await.unwrap(), fiber)
}

/// SDV for `<DefaultLoopFactory as LoopFactory>::create` 的宿主上下文复制
///
/// # Brief
/// 1. 用插件 `apply` 取得的 `PluginRunContext` 装配工厂并创建句柄。
/// 2. 断言句柄在 `run` 前后都能取到上下文，且它跟随源插件的代次状态。
#[tokio::test]
async fn sdv_loop_handle_exposes_plugin_ctx_injected_into_factory() {
    let (_runtime, plugin_ctx, fiber) = host_context().await;
    let handle = DefaultLoopFactory::default()
        .with_plugin_ctx(plugin_ctx.clone())
        .create(input())
        .unwrap();
    let exposed = handle
        .plugin_ctx()
        .expect("factory context is copied to the handle");
    assert!(!exposed.is_cancelled());

    let report = handle.run().await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert!(!handle.plugin_ctx().unwrap().is_cancelled());

    fiber.dispose().await.unwrap();
    assert!(plugin_ctx.is_cancelled());
    assert!(
        handle.plugin_ctx().unwrap().is_cancelled(),
        "the handle must share the generation of the injected context"
    );
}

/// SDV for `<DefaultLoopFactory as LoopFactory>::create` 未注入宿主上下文的缺省行为
///
/// # Brief
/// 1. 用未装配上下文的默认工厂创建句柄。
/// 2. 断言 `plugin_ctx()` 为 `None`，且 Run 仍正常完成。
#[tokio::test]
async fn sdv_loop_handle_without_plugin_ctx_completes_normally() {
    let handle = DefaultLoopFactory::default().create(input()).unwrap();
    assert!(handle.plugin_ctx().is_none());

    let report = handle.run().await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
}
