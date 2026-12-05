//! 集成测试共用：创建持有插件代次上下文的 Cordis 宿主，并发布上下文服务的替身。

// 每个测试文件各自编译一份本模块，其中只有该文件用到的辅助函数会被调用。
#![allow(dead_code)]

#[path = "loop_services.rs"]
pub mod loop_services;

use context_management_contracts::context::ContextApi;
use cordis_plugin_sdk::{InjectSpec, PluginRunContext, Runtime};
use loop_services::ContextService;
use std::sync::{Arc, OnceLock};

/// 创建宿主、发布给定的上下文服务，并捕获一个能看到该服务的插件代次运行上下文。
async fn host_with_context(context: impl ContextApi + 'static) -> (PluginRunContext, Runtime) {
    let host = Runtime::new(tokio::runtime::Handle::current());
    loop_services::publish_context(&host, context).await;
    let captured = Arc::new(OnceLock::new());
    let cell = Arc::clone(&captured);
    host.context()
        .inject(
            "detached-agent-runtime-context",
            InjectSpec::none().require::<ContextService>(),
            move |ctx: PluginRunContext| {
                let cell = Arc::clone(&cell);
                async move {
                    let _ = cell.set(ctx);
                    Ok::<(), std::io::Error>(())
                }
            },
        )
        .await
        .expect("detached context must activate");
    let ctx = captured.get().expect("context captured").clone();
    (ctx, host)
}

/// 创建一个发布了阻塞型上下文替身的 Cordis 代次。
///
/// 返回的宿主必须在测试期间保持存活，否则运行上下文会提前关闭。
pub async fn blocking_context_test_context(
    context: loop_services::BlockingContext,
) -> (PluginRunContext, Runtime) {
    host_with_context(context).await
}

/// 带上下文服务的代次；`context` 记录了上下文替身收到的调用。
pub struct ContextTestContext {
    /// 捕获到的插件代次运行上下文。
    pub ctx: PluginRunContext,
    /// 上下文替身记录的调用序列，用于核对获取与创建的先后。
    pub context: loop_services::TestContext,
    /// 持有代次的宿主；字段只为生命周期，不直接使用。
    _host: Runtime,
}

/// 创建一个发布了上下文服务替身的 Cordis 代次并捕获其运行上下文。
pub async fn context_test_context() -> ContextTestContext {
    let context = loop_services::TestContext::default();
    let (ctx, host) = host_with_context(context.clone()).await;
    ContextTestContext {
        ctx,
        context,
        _host: host,
    }
}
