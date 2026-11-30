//! One plugin instance, two run generations, and an observed cleanup result.
use cordis_rs::{FiberState, Plugin, PluginRunContext, Runtime};
use std::{
    convert::Infallible,
    io,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

struct LifecyclePlugin {
    applied: Arc<AtomicUsize>,
    cleaned: Arc<AtomicUsize>,
}

impl Plugin for LifecyclePlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "example.lifecycle"
    }
    fn prepare(&self, config: ()) -> Result<(), Infallible> {
        Ok(config)
    }

    async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
        let run = self.applied.fetch_add(1, Ordering::SeqCst) + 1; // 记录第几次启动
        let cleaned = self.cleaned.clone(); // 清理回调共享计数
        ctx.defer_sync("run cleanup", move || {
            cleaned.fetch_add(1, Ordering::SeqCst); // 记录这次运行已经清理
            println!("cleanup {run}"); // 观察旧运行先结束
            Ok::<(), io::Error>(())
        })
        .map_err(io::Error::other)?; // 创建资源时登记结束方式
        println!("apply {run}"); // apply 返回后插件仍可保持 Active
        Ok(())
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let applied = Arc::new(AtomicUsize::new(0));
    let cleaned = Arc::new(AtomicUsize::new(0));
    let plugin = LifecyclePlugin {
        applied: applied.clone(),
        cleaned: cleaned.clone(),
    };
    // design:start lifecycle-control
    let fiber = root.plugin(plugin, ()).await?; // 准备配置并接收一个插件实例
    let first = fiber.ready().await?; // 等本次启动稳定，并报告启动失败
    assert_eq!(first.state, FiberState::Active); // 本例没有缺失依赖
    let second = fiber.restart().await?; // 清理旧运行，再执行一次 apply
    assert_eq!(second.state, FiberState::Active); // restart 的结果仍需检查状态
    assert_eq!(first.fiber_id, second.fiber_id); // 重启保留实例身份
    assert_ne!(first.generation_id, second.generation_id); // 两次 apply 使用不同运行代次
    let report = fiber.retire().await?; // 停止新准入，并等待受管退出完成
    assert_eq!(report.final_snapshot.state, FiberState::Disposed); // 取得最终状态
    assert!(report.cleanup_failures.is_empty()); // 检查资源关闭是否失败
    assert!(runtime.snapshot().fibers.is_empty()); // 该实例已从运行登记表移除
    // design:end lifecycle-control
    assert_eq!(applied.load(Ordering::SeqCst), 2);
    assert_eq!(cleaned.load(Ordering::SeqCst), 2);
    Ok(())
}
