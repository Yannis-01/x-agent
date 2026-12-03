//! 发布代次绑定的 Worker Host 工厂，连接实现由本插件拥有。
mod contracts;
use cordis_plugin_sdk::{GenerationCancellation, InjectSpec, Plugin, PluginRunContext, Service};
pub use core_runtime_services::worker_host::WorkerHostService;
use std::{
    convert::Infallible,
    io,
    sync::{Arc, Mutex, PoisonError},
};
use tokio::sync::Notify;

pub struct WorkerHostPlugin;

/// 供可信嵌入式装配与测试显式选择的非 Cordis 工厂。
pub fn standalone_worker_host() -> WorkerHostService {
    WorkerHostService::new(contracts::ManagedFactory { generation: None })
}

impl Plugin for WorkerHostPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        WorkerHostService::NAME
    }

    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }

    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, _: &()) -> Result<(), io::Error> {
        let generation = Arc::new(WorkerHostGeneration {
            cancellation: ctx.cancellation(),
            active: Mutex::new(0),
            idle: Notify::new(),
        });
        // 先登记排空责任，再发布入口，保证任何可用实例都拥有对应的清理动作。
        let owned = Arc::clone(&generation);
        ctx.defer("effect", move || async move {
            owned.drain().await;
            Ok::<_, Infallible>(())
        })
        .map_err(io::Error::other)?;
        ctx.provide(Arc::new(WorkerHostService::new(
            contracts::ManagedFactory {
                generation: Some(generation),
            },
        )))
        .map_err(io::Error::other)?;
        Ok(())
    }
}

pub(crate) struct WorkerHostGeneration {
    cancellation: GenerationCancellation,
    active: Mutex<usize>,
    idle: Notify,
}

impl WorkerHostGeneration {
    pub(crate) fn is_available(&self) -> bool {
        !self.cancellation.is_cancelled()
    }

    fn active_count(&self) -> usize {
        *self.active.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn enter(self: &Arc<Self>) -> Option<ActiveSession> {
        let mut active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        if self.cancellation.is_cancelled() {
            return None;
        }
        *active += 1;
        Some(ActiveSession(self.clone()))
    }

    pub(crate) async fn cancelled(&self) {
        self.cancellation.cancelled().await;
    }

    async fn drain(&self) {
        while self.active_count() != 0 {
            // 单一清理等待者使用 notify_one 的存储许可来覆盖检查与等待之间的空窗。
            self.idle.notified().await;
        }
    }
}

pub(crate) struct ActiveSession(Arc<WorkerHostGeneration>);

impl Drop for ActiveSession {
    fn drop(&mut self) {
        let mut active = self.0.active.lock().unwrap_or_else(PoisonError::into_inner);
        *active -= 1;
        if *active == 0 {
            self.0.idle.notify_one();
        }
    }
}
