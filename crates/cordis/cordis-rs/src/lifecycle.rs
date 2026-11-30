//! Fiber 的公开生命周期类型和用户回调归属。

mod controls;
mod driver;
mod effects;
mod handle;
#[cfg(feature = "loader")]
pub(crate) use handle::AdmissionCallback;
pub(crate) use handle::wait_for_fiber;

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

pub use controls::{ConfigReadError, ConfigRef, ConfigSnapshot, UpdateDecision, UpdatePreview};
pub(crate) use controls::{UpdateControl, UpdateControls};
pub use effects::FiberEffectScope;
pub use handle::FiberHandle;
pub(crate) use handle::PendingAdoption;

#[derive(Clone, Debug)]
pub struct UpdateVeto {
    snapshot: Box<FiberSnapshot>,
    reason: Arc<dyn Error + Send + Sync>,
}
impl UpdateVeto {
    pub fn snapshot(&self) -> &FiberSnapshot {
        &self.snapshot
    }
    pub fn reason(&self) -> &(dyn Error + Send + Sync) {
        self.reason.as_ref()
    }
}
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum UpdateOutcome {
    Committed(FiberSnapshot),
    Vetoed(UpdateVeto),
}
impl UpdateOutcome {
    pub fn snapshot(&self) -> &FiberSnapshot {
        match self {
            Self::Committed(snapshot) => snapshot,
            Self::Vetoed(veto) => &veto.snapshot,
        }
    }
    pub fn into_committed(self) -> Result<FiberSnapshot, UpdateVeto> {
        match self {
            Self::Committed(snapshot) => Ok(snapshot),
            Self::Vetoed(veto) => Err(veto),
        }
    }
}
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum UpdateError {
    #[error("update did not commit: {0}")]
    NotCommitted(#[source] LifecycleError),
    #[error("configuration revision {revision} committed, but activation did not settle: {cause}")]
    AfterCommit {
        revision: u64,
        #[source]
        cause: LifecycleError,
    },
    #[error("update completion was not observed: {0}")]
    OutcomeUnknown(#[source] LifecycleError),
}
impl From<LifecycleError> for UpdateError {
    fn from(error: LifecycleError) -> Self {
        Self::NotCommitted(error)
    }
}

/// A raw configuration update preserves both preparation and commit errors.
#[derive(Debug, thiserror::Error)]
pub enum ConfigUpdateError<E: Error + Send + Sync + 'static> {
    #[error(transparent)]
    Preparation(#[from] crate::UpdatePreparationError<E>),
    #[error(transparent)]
    Commit(#[from] UpdateError),
}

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
    #[error("plugin activation failed: {0:?}")]
    ActivationFailed(Arc<FiberFailure>),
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
    EventScope(#[source] crate::event::DispatchError),
}

impl From<crate::wait_graph::RecursiveWait> for LifecycleError {
    fn from(_: crate::wait_graph::RecursiveWait) -> Self {
        Self::RecursiveWait
    }
}

pub(crate) fn invoking_fibers() -> Arc<[FiberId]> {
    crate::execution::owners()
}

pub(crate) fn invoking_fiber() -> Option<FiberId> {
    crate::execution::current_owner()
}

pub(crate) async fn in_fiber<F: Future>(id: FiberId, future: F) -> F::Output {
    crate::execution::in_owner(id, future).await
}

pub(crate) fn in_fiber_sync<T>(id: FiberId, callback: impl FnOnce() -> T) -> T {
    crate::execution::in_owner_sync(id, callback)
}

type Reply = oneshot::Sender<Result<FiberSnapshot, LifecycleError>>;

enum Command {
    Ready(Reply),
    Restart(Reply),
    Update {
        base_revision: u64,
        payload: PluginPayload,
        reply: oneshot::Sender<Result<UpdateOutcome, UpdateError>>,
    },
}

struct Control {
    config_revision: u64,
    payload: Option<PluginPayload>,
    generation: Option<Arc<Generation>>,
    fiber_effects: Arc<Generation>,
    live_context: Option<Context>,
    terminal: bool,
    cancel_on_stop: bool,
}

pub(crate) struct Fiber {
    id: FiberId,
    plugin_identity: crate::PluginIdentity,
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
    pub(crate) fn plugin_identity(&self) -> crate::PluginIdentity {
        self.plugin_identity
    }
    pub(crate) fn has_plugin_identity(&self, identity: crate::PluginIdentity) -> bool {
        self.control
            .lock()
            .unwrap()
            .payload
            .as_ref()
            .is_some_and(|payload| payload.identity() == identity)
    }
    pub(crate) fn is_plugin<P: crate::Plugin>(&self) -> bool {
        self.control
            .lock()
            .unwrap()
            .payload
            .as_ref()
            .is_some_and(|payload| payload.is::<P>())
    }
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

    fn request_stop(self: &Arc<Self>) -> bool {
        self.request_end(true)
    }
    fn request_retire(self: &Arc<Self>) -> bool {
        self.request_end(false)
    }
    fn request_end(self: &Arc<Self>, cancel: bool) -> bool {
        let (generation, fiber_effects, admitted) = {
            let mut control = self.control.lock().unwrap();
            if control.terminal && (!cancel || control.cancel_on_stop) {
                return false;
            }
            let admitted = !control.terminal;
            control.terminal = true;
            control.cancel_on_stop |= cancel;
            if let Some(generation) = &control.generation {
                generation.set_graceful(!control.cancel_on_stop);
                generation.seal_gate();
            }
            control.fiber_effects.set_graceful(!control.cancel_on_stop);
            control.fiber_effects.seal_gate();
            (
                control.generation.clone(),
                control.fiber_effects.clone(),
                admitted,
            )
        };
        // Gates close first. Cancellation is readable before stop observers;
        // the driver's cleanup barrier opens only after their synchronous front.
        if cancel && let Some(generation) = generation {
            generation.signal_cancelled();
        }
        if cancel {
            fiber_effects.signal_cancelled();
        }
        if admitted {
            self.notify_plugin(crate::PluginChangeKind::Stopping);
            self.stop.send_replace(true);
        }
        admitted
    }

    fn notify_plugin(self: &Arc<Self>, kind: crate::PluginChangeKind) {
        // No framework lock is held across user callbacks. Announcements cannot
        // veto registry/stop decisions; per-generation cancellation is separate.
        self.context.notify_internal::<crate::InternalPlugin>(
            crate::PluginChange {
                fiber: FiberHandle::from_fiber(self.clone()),
                kind,
            },
            Ok,
            "plugin listener failed",
        );
    }

    fn announce_removed(self: &Arc<Self>) {
        self.notify_plugin(crate::PluginChangeKind::Removed);
        self.context
            .inner()
            .observations
            .publish(crate::ObservationKind::FiberRemoved { fiber_id: self.id });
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
