use cordis_rs::{
    EffectHandle, FiberHandle, FiberState, GenerationClosed, InjectSpec, LifecycleError, Plugin,
    PluginRunContext, PreparedPlugin, Runtime,
};
use std::{
    convert::Infallible,
    future::Future,
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio::{runtime::Handle, sync::Notify, time::timeout};

struct CleanupPlugin<F> {
    action: F,
    effect: Arc<OnceLock<EffectHandle>>,
}

impl<F, Fut> Plugin for CleanupPlugin<F>
where
    F: Fn() -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = Result<(), Infallible>> + Send + 'static,
{
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = GenerationClosed;

    fn name(&self) -> &str {
        "cleanup-wait-fixture"
    }

    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }

    fn inject(&self, (): &()) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, context: PluginRunContext, (): &()) -> Result<(), GenerationClosed> {
        self.effect
            .set(context.defer("effect", self.action.clone())?)
            .unwrap();
        Ok(())
    }
}

async fn spawn_cleanup<F, Fut>(runtime: &Runtime, action: F) -> (FiberHandle, EffectHandle)
where
    F: Fn() -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = Result<(), Infallible>> + Send + 'static,
{
    let effect = Arc::new(OnceLock::new());
    let plugin = CleanupPlugin {
        action,
        effect: effect.clone(),
    };
    let fiber = runtime
        .context()
        .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    (fiber, effect.get().unwrap().clone())
}

#[tokio::test(start_paused = true)]
async fn disposing_a_fiber_rejects_cycles_through_another_fibers_effect() {
    let runtime = Runtime::new(Handle::current());
    let first_handle: Arc<OnceLock<FiberHandle>> = Arc::new(OnceLock::new());
    let (second, second_effect) = spawn_cleanup(&runtime, {
        let first_handle = first_handle.clone();
        move || {
            let first = first_handle.get().unwrap().clone();
            async move {
                assert!(matches!(
                    first.settle().await,
                    Err(LifecycleError::RecursiveWait)
                ));
                Ok(())
            }
        }
    })
    .await;
    let (first, _) = spawn_cleanup(&runtime, move || {
        let effect = second_effect.clone();
        async move {
            effect.dispose().await.unwrap();
            Ok(())
        }
    })
    .await;
    first_handle.set(first.clone()).unwrap();

    // 第一个 Fiber 等待自己的清理，清理又通过第二个清理回到第一个 Fiber。
    let report = timeout(Duration::from_secs(1), first.dispose())
        .await
        .expect("框架必须拒绝跨 Fiber 和 Effect 的等待环")
        .unwrap();
    assert_eq!(report.final_snapshot.state, FiberState::Disposed);
    assert!(report.cleanup_failures.is_empty());
    assert_eq!(second.state().state, FiberState::Active);
    second.dispose().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn closing_interrupts_a_preexisting_wait_without_skipping_cleanup() {
    let runtime = Runtime::new(Handle::current());
    let waiting = Arc::new(Notify::new());
    let first_handle: Arc<OnceLock<FiberHandle>> = Arc::new(OnceLock::new());
    let (second, second_effect) = spawn_cleanup(&runtime, {
        let first_handle = first_handle.clone();
        let waiting = waiting.clone();
        move || {
            let first = first_handle.get().unwrap().clone();
            let waiting = waiting.clone();
            async move {
                waiting.notify_one();
                assert!(matches!(
                    first.wait_state(u64::MAX).await,
                    Err(LifecycleError::RecursiveWait)
                ));
                Ok(())
            }
        }
    })
    .await;
    let (first, first_effect) = spawn_cleanup(&runtime, move || {
        let effect = second_effect.clone();
        async move {
            effect.dispose().await.unwrap();
            Ok(())
        }
    })
    .await;
    first_handle.set(first.clone()).unwrap();

    // 先手动启动两个清理，第二个清理先于终止请求开始等待第一个 Fiber。
    let manual = tokio::spawn(async move { first_effect.dispose().await });
    timeout(Duration::from_secs(1), waiting.notified())
        .await
        .unwrap();
    assert!(!manual.is_finished());
    let report = timeout(Duration::from_secs(1), first.dispose())
        .await
        .expect("终止流程必须解除环路，并等待已开始的清理完成")
        .unwrap();
    assert_eq!(report.final_snapshot.state, FiberState::Disposed);
    assert!(report.cleanup_failures.is_empty());
    manual.await.unwrap().unwrap();
    second.dispose().await.unwrap();
}
