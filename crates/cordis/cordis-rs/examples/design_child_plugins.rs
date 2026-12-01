//! Mount a child, restart only that child, then await cascading parent cleanup.
// design:start child-plugins
use cordis_rs::{FiberState, PluginRunContext, Runtime, sdk::FunctionPlugin}; // 引入插件与生命周期入口
use std::{io, sync::Arc}; // 示例使用空配置和统一错误类型

#[tokio::main(flavor = "current_thread")] // 为 Cordis 提供正在运行的异步执行环境
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let runtime = Runtime::new(tokio::runtime::Handle::current()); // 创建一套插件运行域
    let child = FunctionPlugin::new(
        "example.child",
        |ctx: PluginRunContext, _: Arc<()>| async move {
            println!("child started"); // 每次子插件 apply 都会打印一次
            ctx.defer_sync("child cleanup", || {
                println!("child cleanup"); // 重启或父级退出时执行
                Ok::<(), io::Error>(())
            })
            .map_err(io::Error::other)?; // 为这次子插件运行登记清理
            Ok::<(), io::Error>(())
        },
    );
    let parent = FunctionPlugin::new(
        "example.parent",
        move |ctx: PluginRunContext, _: Arc<()>| {
            let child = child.clone(); // 每次父级运行都可以使用这份子插件定义
            async move {
                println!("parent started"); // 本例中父插件只启动一次
                ctx.defer_sync("parent cleanup", || {
                    println!("parent cleanup"); // 子插件退出后才执行
                    Ok::<(), io::Error>(())
                })
                .map_err(io::Error::other)?; // 登记父插件自己的清理动作
                let child = ctx.plugin(child, ()).await.map_err(io::Error::other)?; // 校验配置、启动子插件并登记父级清理
                let first = child.ready().await.map_err(io::Error::other)?; // 检查子插件本次启动结果
                assert_eq!(first.state, FiberState::Active); // 本例没有缺失依赖
                let next = child.restart().await.map_err(io::Error::other)?; // 只重启这个子实例
                assert_eq!(next.state, FiberState::Active); // 确认新运行已经启动
                assert_eq!(first.fiber_id, next.fiber_id); // 重启保留子实例身份与父级归属
                assert_ne!(first.generation_id, next.generation_id); // 子插件换了一次运行
                Ok::<(), io::Error>(())
            }
        },
    );
    let parent = runtime.context().plugin(parent, ()).await?; // 宿主只挂载父插件
    let startup = parent.ready().await; // 保存启动结果，随后统一等待退出
    let closed = parent.retire().await; // 结束父级，并等待仍归它管理的子插件退出
    assert_eq!(startup?.state, FiberState::Active); // 本例父级应当启动成功
    let report = closed?; // 取得父级及其受管资源的退出报告
    assert_eq!(report.final_snapshot.state, FiberState::Disposed); // 确认父级退出流程结束
    assert!(report.cleanup_failures.is_empty()); // 检查级联清理是否报告错误
    assert!(runtime.snapshot().fibers.is_empty()); // 父、子实例均已从登记表移除
    Ok(())
}
// design:end child-plugins
