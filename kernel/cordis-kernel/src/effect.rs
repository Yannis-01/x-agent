//! 代次登记闸门、清理领取及显式释放句柄。

use crate::{
    FiberId,
    wait_graph::{WaitEdge, WaitNode},
};
use std::{
    collections::BTreeMap,
    error::Error,
    fmt,
    future::Future,
    pin::Pin,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::{runtime::Handle, sync::watch};

pub(crate) type CleanupError = Box<dyn Error + Send + Sync>;
type CleanupFuture = Pin<Box<dyn Future<Output = Result<(), CleanupError>> + Send>>;
pub(crate) type Cleanup = Box<dyn FnOnce() -> CleanupFuture + Send>;

type CleanupResult = Result<(), CleanupFailure>;
type CloseResult = Arc<[CleanupFailure]>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GenerationClosed;

impl fmt::Display for GenerationClosed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("插件运行代次已关闭")
    }
}

impl Error for GenerationClosed {}

#[derive(Debug)]
pub(crate) enum RegistrationError<E> {
    Closed(GenerationClosed),
    Publish(E),
}

#[derive(Clone, Debug)]
pub enum CleanupFailureKind {
    Action(Arc<dyn Error + Send + Sync>),
    Panicked,
    Cancelled,
    RecursiveWait,
}

impl CleanupFailureKind {
    pub(crate) fn diagnostic_reason(&self) -> &'static str {
        match self {
            Self::Action(_) => "清理动作返回错误",
            Self::Panicked => "清理任务发生 panic",
            Self::Cancelled => "执行器取消了清理任务",
            Self::RecursiveWait => "清理任务存在递归等待",
        }
    }
}

#[derive(Clone, Debug)]
pub struct CleanupFailure {
    label: Arc<str>,
    kind: CleanupFailureKind,
}

impl CleanupFailure {
    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn kind(&self) -> &CleanupFailureKind {
        &self.kind
    }
}

impl fmt::Display for CleanupFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "清理 {} 失败：", self.label)?;
        match &self.kind {
            CleanupFailureKind::Action(error) => write!(f, "{error}"),
            kind => f.write_str(kind.diagnostic_reason()),
        }
    }
}

impl Error for CleanupFailure {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match &self.kind {
            CleanupFailureKind::Action(error) => Some(error.as_ref()),
            _ => None,
        }
    }
}

/// 可保留到代次退出之后的只读取消信号。
#[derive(Clone, Debug)]
pub struct GenerationCancellation {
    sealed: Arc<AtomicBool>,
    signal: watch::Receiver<bool>,
}

impl GenerationCancellation {
    pub fn is_cancelled(&self) -> bool {
        self.sealed.load(Ordering::Acquire) || self.signal.has_changed().is_err()
    }

    pub async fn cancelled(&self) {
        let mut signal = self.signal.clone();
        if !self.is_cancelled() {
            let _ = signal.wait_for(|&sealed| sealed).await;
        }
    }
}

#[derive(Default)]
struct Gate {
    next_id: u64,
    entries: BTreeMap<u64, Arc<Effect>>,
    closing: bool,
}

pub(crate) struct Generation {
    executor: Handle,
    owner: Option<FiberId>,
    sealed: Arc<AtomicBool>,
    cancellation: watch::Sender<bool>,
    gate: Mutex<Gate>,
    result: watch::Sender<Option<CloseResult>>,
}

impl Generation {
    pub(crate) fn new(executor: Handle, owner: Option<FiberId>) -> Arc<Self> {
        Arc::new(Self {
            executor,
            owner,
            sealed: Arc::new(AtomicBool::new(false)),
            cancellation: watch::channel(false).0,
            gate: Mutex::new(Gate::default()),
            result: watch::channel(None).0,
        })
    }

    pub(crate) fn cancellation(&self) -> GenerationCancellation {
        GenerationCancellation {
            sealed: self.sealed.clone(),
            signal: self.cancellation.subscribe(),
        }
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.sealed.load(Ordering::Acquire)
    }

    pub(crate) async fn cancelled(&self) {
        self.cancellation().cancelled().await;
    }

    pub(crate) fn seal(&self) {
        self.seal_gate();
        self.signal_cancelled();
    }

    pub(crate) fn seal_gate(&self) {
        // 闸门与资源发布共用提交边界，唤醒操作由调用方在退出外层锁后执行。
        let _gate = self.gate.lock().expect("代次登记闸门已损坏");
        self.sealed.store(true, Ordering::Release);
    }

    pub(crate) fn signal_cancelled(&self) {
        self.cancellation.send_if_modified(|state| {
            let changed = !*state;
            *state = true;
            changed
        });
    }

    pub(crate) fn with_open<T>(&self, action: impl FnOnce() -> T) -> Result<T, GenerationClosed> {
        let _gate = self.gate.lock().expect("代次登记闸门已损坏");
        if self.is_cancelled() {
            return Err(GenerationClosed);
        }
        // 仅允许运行时内部的短提交。回调、析构和唤醒由调用方放在锁外。
        Ok(action())
    }

    pub(crate) fn register<F, Fut, E>(
        self: &Arc<Self>,
        label: impl Into<Arc<str>>,
        cleanup: F,
    ) -> Result<EffectHandle, GenerationClosed>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<(), E>> + Send + 'static,
        E: Into<CleanupError> + 'static,
    {
        let cleanup: Cleanup = Box::new(|| Box::pin(async { cleanup().await.map_err(Into::into) }));
        match self.register_with(label, cleanup, || Ok::<_, std::convert::Infallible>(())) {
            Ok(((), handle)) => Ok(handle),
            Err(RegistrationError::Closed(error)) => Err(error),
            Err(RegistrationError::Publish(error)) => match error {},
        }
    }

    pub(crate) fn register_with<R, E>(
        self: &Arc<Self>,
        label: impl Into<Arc<str>>,
        cleanup: Cleanup,
        publish: impl FnOnce() -> Result<R, E>,
    ) -> Result<(R, EffectHandle), RegistrationError<E>> {
        let label = label.into();
        let mut gate = self.gate.lock().expect("代次登记闸门已损坏");
        if self.is_cancelled() {
            return Err(RegistrationError::Closed(GenerationClosed));
        }
        let id = gate.next_id;
        let next_id = id.checked_add(1).expect("代次清理 ID 已耗尽");
        // 只有登记成功才接收 cleanup。同步区间不运行用户清理动作。
        let publication = publish().map_err(RegistrationError::Publish)?;
        let effect = Arc::new(Effect {
            id,
            label,
            executor: self.executor.clone(),
            owner: Arc::downgrade(self),
            cleanup: Mutex::new(Some(cleanup)),
            result: watch::channel(None).0,
        });
        gate.next_id = next_id;
        gate.entries.insert(id, effect.clone());
        Ok((publication, EffectHandle::new(effect)))
    }

    pub(crate) fn start_close(self: &Arc<Self>) {
        self.seal();
        let entries = {
            let mut gate = self.gate.lock().expect("代次登记闸门已损坏");
            if gate.closing {
                None
            } else {
                gate.closing = true;
                Some(std::mem::take(&mut gate.entries))
            }
        };
        if let Some(entries) = entries {
            let owner = self.clone();
            self.executor.spawn(async move {
                let mut failures = Vec::new();
                for effect in entries.into_values().rev() {
                    let id = Arc::as_ptr(&effect) as usize;
                    let _wait = owner.owner.map(|fiber| WaitEdge::closing(fiber, id));
                    if let Err(error) = effect.wait_cleanup().await {
                        failures.push(error);
                    }
                }
                owner.result.send_replace(Some(failures.into()));
            });
        }
    }

    pub(crate) async fn close(self: &Arc<Self>) -> CloseResult {
        self.start_close();
        completed(&self.result).await
    }

    fn forget_finished(&self, id: u64) {
        let removed = self
            .gate
            .lock()
            .expect("代次登记闸门已损坏")
            .entries
            .remove(&id);
        drop(removed);
    }
}

struct Effect {
    id: u64,
    label: Arc<str>,
    executor: Handle,
    owner: Weak<Generation>,
    cleanup: Mutex<Option<Cleanup>>,
    result: watch::Sender<Option<CleanupResult>>,
}

tokio::task_local! {
    static ACTIVE_CLEANUP: Arc<Effect>;
}

pub(crate) fn invoking_cleanup() -> Option<WaitNode> {
    ACTIVE_CLEANUP
        .try_with(|effect| WaitNode::Effect(Arc::as_ptr(effect) as usize))
        .ok()
}

impl Effect {
    async fn wait_cleanup(self: &Arc<Self>) -> CleanupResult {
        self.start();
        completed(&self.result).await
    }

    fn failure(&self, kind: CleanupFailureKind) -> CleanupFailure {
        CleanupFailure {
            label: self.label.clone(),
            kind,
        }
    }

    fn start(self: &Arc<Self>) {
        let cleanup = self.cleanup.lock().expect("资源清理领取锁已损坏").take();
        let Some(cleanup) = cleanup else { return };

        let effect = self.clone();
        // 清理任务由运行时持有。等待者取消后仍执行，且用户 panic 不会中断其他清理。
        let action = self
            .executor
            .spawn(ACTIVE_CLEANUP.scope(effect.clone(), async move { cleanup().await }));
        self.executor.spawn(async move {
            let result = match action.await {
                Ok(Ok(())) => Ok(()),
                Ok(Err(error)) => Err(effect.failure(CleanupFailureKind::Action(error.into()))),
                Err(error) if error.is_panic() => {
                    crate::panic_boundary::discard(error.into_panic());
                    Err(effect.failure(CleanupFailureKind::Panicked))
                }
                Err(_) => Err(effect.failure(CleanupFailureKind::Cancelled)),
            };
            effect.result.send_replace(Some(result));
            if let Some(owner) = effect.owner.upgrade() {
                owner.forget_finished(effect.id);
            }
        });
    }
}

/// 精确引用一条清理记录。丢弃句柄后代次仍持有清理责任。
#[derive(Clone)]
pub struct EffectHandle {
    effect: Arc<Effect>,
    wait_guard: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
}

impl fmt::Debug for EffectHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EffectHandle")
            .field("label", &self.effect.label)
            .finish()
    }
}

impl EffectHandle {
    fn new(effect: Arc<Effect>) -> Self {
        Self {
            effect,
            wait_guard: None,
        }
    }

    /// 资源实现可补足只在调用者上下文中可判定的等待禁用条件。
    pub(crate) fn reject_wait(mut self, guard: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        self.wait_guard = Some(Arc::new(guard));
        self
    }

    pub async fn dispose(&self) -> Result<(), CleanupFailure> {
        if self.wait_guard.as_ref().is_some_and(|guard| guard()) {
            return Err(self.effect.failure(CleanupFailureKind::RecursiveWait));
        }
        // 两端的 Arc 在等待期间存活，地址可作为本次资源 occurrence 的标识。
        let target = WaitNode::Effect(Arc::as_ptr(&self.effect) as usize);
        let recursive = |_| self.effect.failure(CleanupFailureKind::RecursiveWait);
        WaitEdge::enter(WaitNode::current(), target)
            .map_err(recursive)?
            .until(self.effect.wait_cleanup())
            .await
            .map_err(recursive)?
    }
}

async fn completed<T: Clone>(sender: &watch::Sender<Option<T>>) -> T {
    let mut receiver = sender.subscribe();
    let result = receiver
        .wait_for(Option::is_some)
        .await
        .expect("结果发布者仍在作用域内");
    result.as_ref().expect("已发布清理结果").clone()
}

#[cfg(test)]
#[path = "../tests/unit/effect/tests.rs"]
mod tests;
