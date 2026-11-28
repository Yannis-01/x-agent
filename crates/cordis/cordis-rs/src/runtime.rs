//! 每个 Runtime 隔离插件驻留、资源和类型化服务目录。

use crate::context::Context;
use crate::event::EventStore;
use crate::lifecycle::FiberSnapshot;
use crate::observation::ObservationHub;
use crate::registry::Registry;
use crate::service::ServiceStore;
use std::sync::{
    Arc, Mutex, MutexGuard,
    atomic::{AtomicU64, Ordering},
};
use tokio::runtime::Handle;

static NEXT_RUNTIME: AtomicU64 = AtomicU64::new(1);

/// 可克隆的运行时句柄。克隆共享目录和 Fiber 驻留信息，适合在应用层传递。
#[derive(Clone)]
pub struct Runtime {
    inner: Arc<RuntimeInner>,
}

pub struct RuntimeSnapshot {
    pub fibers: Vec<FiberSnapshot>,
}

impl Runtime {
    /// 使用调用方持有的 Tokio 执行器。应用应在执行器退出前收束已挂载的插件。
    pub fn new(executor: Handle) -> Self {
        let microtasks = crate::microtask::Microtasks::new(executor.clone());
        let observations = ObservationHub::new(executor.clone());
        let loggers = crate::logger::LoggerState::new(observations.clone());
        let id = NEXT_RUNTIME
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .expect("runtime identity exhausted");
        let mut catalog = Catalog::default();
        let key = crate::service::ServiceView::root(id).key::<crate::LoggerService>();
        let builtin = catalog.services.candidate(
            key,
            Arc::new(crate::LoggerService::builtin(loggers.clone())),
        );
        catalog.services.publish_batch(&[builtin]);
        Self {
            inner: Arc::new(RuntimeInner {
                microtasks,
                root_view: crate::context::ContextView::root(),
                id,
                executor,
                registry: Registry::default(),
                observations,
                loggers,
                catalog: Mutex::new(catalog),
                owned_plugins: Mutex::default(),
                next_realm: AtomicU64::new(1),
            }),
        }
    }

    /// Run host Rust code on the same FIFO reaction queue as plugin callbacks.
    /// Framework await boundaries yield even for already-completed results.
    pub fn run<F>(
        &self,
        future: F,
    ) -> impl std::future::Future<Output = Result<F::Output, crate::CallbackError>>
    + Send
    + 'static
    + use<F>
    where
        F: std::future::Future + Send + 'static,
        F::Output: Send + 'static,
    {
        let call = crate::execution::start(&self.inner.microtasks, future);
        async move { call.await.map_err(crate::CallbackError::with_source) }
    }

    /// 创建根访问视图，服务位置和事件作用域可由调用方继续派生。
    pub fn context(&self) -> Context {
        Context::from_runtime(Arc::clone(&self.inner))
    }

    /// 读取注册表中的观测快照，用于状态查询，采样本身不推进生命周期。
    pub fn snapshot(&self) -> RuntimeSnapshot {
        RuntimeSnapshot {
            fibers: self.inner.registry.snapshot(),
        }
    }

    pub fn observations(&self) -> ObservationHub {
        self.inner.observations.clone()
    }
}

pub(crate) struct RuntimeInner {
    pub(crate) microtasks: crate::microtask::Microtasks,
    pub(crate) root_view: crate::context::ContextView,
    pub(crate) owned_plugins: Mutex<crate::resources::OwnershipTree>,
    pub(crate) id: u64,
    pub(crate) executor: Handle,
    pub(crate) registry: Registry,
    pub(crate) observations: ObservationHub,
    pub(crate) loggers: Arc<crate::logger::LoggerState>,
    catalog: Mutex<Catalog>,
    next_realm: AtomicU64,
}

impl RuntimeInner {
    pub(crate) fn catalog(&self) -> MutexGuard<'_, Catalog> {
        self.catalog.lock().expect("runtime catalog mutex poisoned")
    }

    pub(crate) fn allocate_realm_id(&self) -> u64 {
        // 同一 Runtime 的根 Context 可能被重复获取，私有 Realm 仍需使用同一编号源。
        self.next_realm
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .expect("服务 Realm 编号已耗尽")
    }
}

// Service 和 Event 共用一个提交边界，避免观察到只发布了部分能力的 generation。
#[derive(Default)]
pub(crate) struct Catalog {
    pub(crate) services: ServiceStore,
    pub(crate) events: EventStore,
}

#[cfg(test)]
#[path = "../tests/unit/runtime/tests.rs"]
mod tests;
