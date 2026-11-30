//! Explicit host executor, Cordis runtime creation, plugin mounting and shutdown.
use cordis_rs::{FiberState, PluginRunContext, Runtime, sdk::FunctionPlugin};
use std::{convert::Infallible, io, sync::Arc, time::Duration};

type DemoResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

fn main() -> DemoResult {
    let plugin = FunctionPlugin::new(
        "example.runtime-architecture",
        |ctx: PluginRunContext, _: Arc<()>| async move {
            println!("plugin active");
            ctx.defer_sync("runtime example cleanup", || {
                println!("plugin cleanup");
                Ok::<_, Infallible>(())
            })
            .map_err(io::Error::other)?;
            Ok::<_, io::Error>(())
        },
    );

    // design:start host-executor
    let executor = tokio::runtime::Builder::new_multi_thread() // 创建宿主异步执行环境
        .enable_all() // 启用本次构建支持的 I/O、计时等运行设施
        .build()?; // 取得 Tokio Runtime
    // design:end host-executor

    let result = executor.block_on(async move {
        // design:start cordis-mount
        let cordis = Runtime::new(tokio::runtime::Handle::current()); // 将执行器句柄交给 Cordis
        let root = cordis.context(); // 取得插件装配入口
        let fiber = root.plugin(plugin, ()).await?; // 校验配置、挂载插件并确认启动结果
        let startup = fiber.ready().await; // 取得本次启动结果，可能包含 Pending 或错误
        // design:end cordis-mount

        // design:start cordis-shutdown
        let closed = fiber.dispose().await; // 等待插件及其已登记资源关闭
        let startup = startup?; // 报告启动错误前先完成上述退出尝试
        let report = closed?; // 取得实际关闭报告
        assert_eq!(startup.state, FiberState::Active); // 本例无缺失依赖，检查预期状态
        assert!(report.cleanup_failures.is_empty()); // 检查本次资源清理结果
        assert!(cordis.snapshot().fibers.is_empty()); // 确认实例已从登记表移除
        // design:end cordis-shutdown
        Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
    });

    // design:start executor-shutdown
    executor.shutdown_timeout(Duration::from_secs(2)); // 插件退出流程结束后收束执行环境
    // design:end executor-shutdown
    result
}
