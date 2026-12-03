//! 集成测试共用：创建只用于持有插件代次上下文的 Cordis 宿主。

use cordis_plugin_sdk::{InjectSpec, PluginRunContext, Runtime};
use std::sync::{Arc, OnceLock};

/// 测试用 Cordis 代次守卫。
///
/// Controller/Service 的代次清理登记在 `ctx` 上；守卫必须在测试期间存活，否则
/// `ctx` 会提前关闭。测试本身不依赖该代次的任何服务。
pub struct TestContext {
    /// 捕获到的插件代次运行上下文。
    pub ctx: PluginRunContext,
    /// 持有代次的宿主；字段只为生命周期，不直接使用。
    _host: Runtime,
}

/// 创建一个空的 Cordis 代次并捕获其运行上下文。
pub async fn test_context() -> TestContext {
    let host = Runtime::new(tokio::runtime::Handle::current());
    let captured = Arc::new(OnceLock::new());
    let cell = Arc::clone(&captured);
    host.context()
        .inject(
            "detached-agent-runtime-context",
            InjectSpec::none(),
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
    TestContext { ctx, _host: host }
}
