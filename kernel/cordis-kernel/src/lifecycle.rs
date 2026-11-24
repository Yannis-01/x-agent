//! Fiber 的公开生命周期类型和用户回调归属。

mod controls;
mod driver;
mod handle;

use crate::{Context, effect::Generation, plugin::PluginPayload};
use std::{
    error::Error,
    future::Future,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::sync::{mpsc, oneshot, watch};

pub use controls::UpdatePreview;
pub(crate) use controls::{UpdateControl, UpdateControls};
pub use handle::FiberHandle;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FiberId(u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GenerationId(u64);

static NEXT_FIBER: AtomicU64 = AtomicU64::new(1);
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

fn allocate(next: &AtomicU64) -> u64 {
    next.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .expect("进程内运行标识耗尽")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FiberState {
    Loading,
    Active,
    Pending,
    Failed,
    Unloading,
    Disposed,
}

#[derive(Debug, Clone)]
pub struct FiberFailure {
    pub generation_id: GenerationId,
    pub cause: Arc<dyn Error + Send + Sync>,
    pub cleanup_failures: Arc<[crate::CleanupFailure]>,
}

#[derive(Debug, Clone)]
pub struct FiberSnapshot {
    pub fiber_id: FiberId,
    pub plugin_name: Arc<str>,
    pub spawn_origin: Option<FiberId>,
    pub state: FiberState,
    pub revision: u64,
    pub config_revision: u64,
    pub generation_id: Option<GenerationId>,
    pub missing_dependencies: Vec<&'static str>,
    pub failure: Option<Arc<FiberFailure>>,
}

#[derive(Debug, Clone)]
pub struct DisposeReport {
    pub final_snapshot: FiberSnapshot,
    pub cleanup_failures: Arc<[crate::CleanupFailure]>,
}

#[derive(Debug, thiserror::Error)]
pub enum LifecycleError {
    #[error("Fiber 已开始终止")]
    Closing,
    #[error("Fiber 操作将形成递归等待")]
    RecursiveWait,
    #[error("更新候选不属于当前 Fiber 或配置修订")]
    StaleChange,
    #[error("配置更新被拒绝")]
    UpdateDenied(#[source] crate::plugin::BoxError),
    #[error("更新控制回调发生 panic")]
    UpdatePanicked,
    #[error("执行器停止了 Fiber 生命周期任务")]
    DriverStopped,
    #[error("无法创建新代次的事件作用域")]
    Scope(#[source] crate::event::DispatchError),
}

impl From<crate::wait_graph::RecursiveWait> for LifecycleError {
    fn from(_: crate::wait_graph::RecursiveWait) -> Self {
        Self::RecursiveWait
    }
}

tokio::task_local! {
    static OWNERS: Arc<[FiberId]>;
}

pub(crate) fn invoking_fibers() -> Arc<[FiberId]> {
    OWNERS.try_with(Arc::clone).unwrap_or_default()
}

pub(crate) fn invoking_fiber() -> Option<FiberId> {
    OWNERS
        .try_with(|owners| owners.last().copied())
        .ok()
        .flatten()
}

pub(crate) async fn in_fiber<F: Future>(id: FiberId, future: F) -> F::Output {
    let mut owners = invoking_fibers().to_vec();
    owners.push(id);
    OWNERS.scope(owners.into(), future).await
}

type Reply = oneshot::Sender<Result<FiberSnapshot, LifecycleError>>;

enum Command {
    Ready(Reply),
    Restart(Reply),
    Update {
        base_revision: u64,
        payload: PluginPayload,
        reply: Reply,
    },
}

struct Control {
    config_revision: u64,
    payload: Option<PluginPayload>,
    generation: Option<Arc<Generation>>,
    terminal: bool,
}

pub(crate) struct Fiber {
    id: FiberId,
    parent: Context,
    context: Context,
    control: Mutex<Control>,
    state: RwLock<FiberSnapshot>,
    revisions: watch::Sender<u64>,
    stop: watch::Sender<bool>,
    disposed: watch::Sender<Option<TerminalOutcome>>,
    commands: mpsc::UnboundedSender<Command>,
}

#[derive(Clone)]
enum TerminalOutcome {
    Disposed(DisposeReport),
    DriverStopped,
}

impl Fiber {
    pub(crate) fn id(&self) -> FiberId {
        self.id
    }

    pub(crate) fn snapshot(&self) -> FiberSnapshot {
        self.state.read().unwrap().clone()
    }

    fn replace_snapshot(&self, next: FiberSnapshot) -> FiberSnapshot {
        std::mem::replace(&mut self.state.write().unwrap(), next)
    }

    fn notify_revision(&self, revision: u64) {
        self.revisions.send_replace(revision);
    }

    fn driver_stopped(&self) -> bool {
        matches!(
            &*self.disposed.borrow(),
            Some(TerminalOutcome::DriverStopped)
        )
    }

    async fn observe_state(
        &self,
        predicate: impl Fn(&FiberSnapshot) -> bool,
    ) -> Result<FiberSnapshot, LifecycleError> {
        let mut observer = self.revisions.subscribe();
        loop {
            if self.driver_stopped() {
                return Err(LifecycleError::DriverStopped);
            }
            let snapshot = self.snapshot();
            if predicate(&snapshot) {
                return Ok(snapshot);
            }
            observer
                .changed()
                .await
                .map_err(|_| LifecycleError::DriverStopped)?;
        }
    }

    fn request_stop(&self) -> bool {
        let generation = {
            let mut control = self.control.lock().unwrap();
            if control.terminal {
                return false;
            }
            control.terminal = true;
            if let Some(generation) = &control.generation {
                generation.seal_gate();
            }
            control.generation.clone()
        };
        // 闸门先关闭，锁外再唤醒仲裁器及监听代次取消的调用。
        self.stop.send_replace(true);
        if let Some(generation) = generation {
            generation.signal_cancelled();
        }
        true
    }

    fn is_stopping(&self) -> bool {
        self.control.lock().unwrap().terminal
    }

    async fn wait_stop(&self) {
        let mut signal = self.stop.subscribe();
        let _ = signal.wait_for(|stopping| *stopping).await;
    }

    async fn wait_disposed(&self) -> Result<DisposeReport, LifecycleError> {
        let mut reports = self.disposed.subscribe();
        let outcome = reports
            .wait_for(Option::is_some)
            .await
            .map_err(|_| LifecycleError::DriverStopped)?;
        match &*outcome {
            Some(TerminalOutcome::Disposed(report)) => Ok(report.clone()),
            _ => Err(LifecycleError::DriverStopped),
        }
    }
}
