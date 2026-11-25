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
        let observations = ObservationHub::new(executor.clone());
        Self {
            inner: Arc::new(RuntimeInner {
                id: NEXT_RUNTIME.fetch_add(1, Ordering::Relaxed),
                executor,
                registry: Registry::default(),
                observations,
                catalog: Mutex::new(Catalog::default()),
                next_realm: AtomicU64::new(1),
            }),
        }
    }

    /// 创建根访问视图，服务位置和事件作用域可由调用方继续派生。
    pub fn context(&self) -> Context {
        Context::root(Arc::clone(&self.inner))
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
    pub(crate) id: u64,
    pub(crate) executor: Handle,
    pub(crate) registry: Registry,
    pub(crate) observations: ObservationHub,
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
