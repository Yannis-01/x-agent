//! Replace an owned child after its parent is active, then await cascading cleanup.
use cordis_rs::{
    FiberHandle, FiberState, PluginRunContext, PreparedPlugin, Runtime, sdk::FunctionPlugin,
};
use std::{
    io,
    sync::{Arc, OnceLock},
};

type DemoResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

fn child_plugin(name: &'static str) -> FunctionPlugin<()> {
    FunctionPlugin::new(name, move |ctx: PluginRunContext, _: Arc<()>| async move {
        println!("{name} started"); // 区分新旧插件定义各自的初始化
        ctx.defer_sync("child cleanup", move || {
            println!("{name} cleanup"); // 观察旧实例退出和新实例的级联清理
            Ok::<(), io::Error>(())
        })
        .map_err(io::Error::other)?; // 把这次运行的清理交给框架
        Ok::<(), io::Error>(())
    })
}

// design:start replace-child
async fn replace_child(
    owner: &PluginRunContext, // 父插件当前运行的有效上下文
    old_child: &FiberHandle,  // 此前通过 owner.plugin 挂载的旧实例
) -> DemoResult<FiberHandle> {
    let prepared = PreparedPlugin::prepare(child_plugin("child-v2"), ())?; // 先准备新定义，失败时旧实例继续运行
    let old_id = old_child.id(); // 记住旧实例身份
    let stopped = old_child.retire().await?; // 等待旧实例清理并移出登记表
    if !stopped.cleanup_failures.is_empty() {
        return Err(io::Error::other("old child cleanup failed").into()); // 本例在清理失败时停止替换
    }
    let new_child = owner.mount(prepared).await?; // 重新登记到父级当前运行的清理范围
    let state = new_child.ready().await?; // 检查新实例的启动结果
    assert_eq!(state.state, FiberState::Active); // 本例无外部依赖，预期立即可用
    assert_ne!(old_id, new_child.id()); // 整体替换创建新的 FiberId
    assert_eq!(old_child.state().state, FiberState::Disposed); // 旧实例已经结束
    Ok(new_child) // 返回后继句柄，供后续查询或管理
}
// design:end replace-child

#[tokio::main(flavor = "current_thread")]
async fn main() -> DemoResult {
    let runtime = Runtime::new(tokio::runtime::Handle::current()); // 宿主提供执行环境
    let handoff = Arc::new(OnceLock::<(PluginRunContext, FiberHandle)>::new()); // 仅供演示入口取得父级上下文和旧子句柄
    let output = handoff.clone(); // 父级初始化完成后交付给演示入口
    let parent = FunctionPlugin::new(
        "example.parent",
        move |ctx: PluginRunContext, _: Arc<()>| {
            let output = output.clone();
            async move {
                println!("parent started"); // 本例父插件只初始化一次
                ctx.defer_sync("parent cleanup", || {
                    println!("parent cleanup"); // 等待新子实例结束后执行
                    Ok::<(), io::Error>(())
                })
                .map_err(io::Error::other)?; // 登记父级自己的清理
                let old_child = ctx
                    .plugin(child_plugin("child-v1"), ())
                    .await
                    .map_err(io::Error::other)?; // 初次挂载建立父子归属
                output
                    .set((ctx.clone(), old_child))
                    .map_err(|_| io::Error::other("parent context already handed off"))?; // 保存当前运行入口
                Ok::<(), io::Error>(())
            }
        },
    );
    let parent = runtime.context().plugin(parent, ()).await?; // 接收父插件
    let startup = parent.ready().await; // 等父插件完成当前启动检查
    let replaced: DemoResult<FiberHandle> = async {
        let active = startup?;
        assert_eq!(active.state, FiberState::Active); // 在父级 Active 后执行替换
        let (owner, old_child) = handoff
            .get()
            .ok_or_else(|| io::Error::other("missing child"))?;
        assert_eq!(old_child.ready().await?.state, FiberState::Active); // 确认旧实例已启动
        let new_child = replace_child(owner, old_child).await?; // 只替换子模块
        assert_eq!(parent.state().generation_id, active.generation_id); // 父级这次运行保持不变
        Ok(new_child)
    }
    .await;
    let closed = parent.retire().await; // 无论替换结果如何，都先尝试完成父级收尾
    let new_child = replaced?; // 收尾后再报告替换错误
    let report = closed?;
    assert!(report.cleanup_failures.is_empty()); // 检查父级级联清理结果
    assert_eq!(new_child.state().state, FiberState::Disposed); // 后继仍归父级管理，已经随父级退出
    assert!(runtime.snapshot().fibers.is_empty()); // 新旧子实例及父实例均已移除
    Ok(())
}
