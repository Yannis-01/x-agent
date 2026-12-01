//! Blue/green service routing composed over native realms, fibers and leases.
use crate::{
    Context, DisposeReport, FiberHandle, FiberId, FiberSnapshot, FiberState, GenerationClosed,
    LifecycleError, Plugin, PluginRunContext, PreparedPlugin, Service, ServiceLease,
    ServiceLookupError,
};
use std::{
    marker::PhantomData,
    sync::{Arc, Mutex},
};

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SwapError {
    #[error("service slot is closing")]
    Closing,
    #[error("slot revision conflict: expected {expected}, actual {actual}")]
    Conflict { expected: u64, actual: u64 },
    #[error(transparent)]
    Lifecycle(#[from] LifecycleError),
    #[error(transparent)]
    Mount(#[from] crate::MountError),
    #[error("candidate settled in {state:?}")]
    Candidate {
        state: FiberState,
        snapshot: Box<FiberSnapshot>,
    },
    #[error(transparent)]
    MissingService(#[from] ServiceLookupError),
}

#[derive(Clone, Debug)]
pub struct SlotChange {
    revision: u64,
    active: Option<FiberId>,
    retiring: Option<FiberId>,
}
impl SlotChange {
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn active(&self) -> Option<FiberId> {
        self.active
    }
    pub fn retiring(&self) -> Option<FiberId> {
        self.retiring
    }
}
#[derive(Clone, Debug)]
pub struct SlotStatus {
    revision: u64,
    active: Option<FiberSnapshot>,
    retiring: Vec<FiberSnapshot>,
    closing: bool,
}
impl SlotStatus {
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn active(&self) -> Option<&FiberSnapshot> {
        self.active.as_ref()
    }
    pub fn retiring(&self) -> &[FiberSnapshot] {
        &self.retiring
    }
    pub fn is_closing(&self) -> bool {
        self.closing
    }
}

struct Active {
    view: Context,
    fiber: FiberHandle,
}
#[derive(Default)]
struct State {
    revision: u64,
    active: Option<Active>,
    retiring: Vec<FiberHandle>,
    closing: bool,
    starting: Vec<Arc<Starting>>,
}
struct Starting {
    stop: tokio::sync::watch::Sender<bool>,
    done: tokio::sync::watch::Sender<bool>,
    fiber: Mutex<Option<FiberHandle>>,
}
impl Starting {
    fn pending(&self) -> bool {
        !*self.done.borrow()
            || self
                .fiber
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|fiber| fiber.dispose_report().is_none())
    }
}
struct StartingGuard(Arc<Starting>);
impl Drop for StartingGuard {
    fn drop(&mut self) {
        let fiber = self.0.fiber.lock().unwrap().clone();
        self.0.done.send_replace(true);
        if let Some(fiber) = fiber {
            fiber.request_dispose();
        }
    }
}

impl State {
    fn commit(&mut self, active: Option<Active>) -> (SlotChange, Option<Active>) {
        let previous = std::mem::replace(&mut self.active, active);
        self.revision = self
            .revision
            .checked_add(1)
            .expect("slot revision exhausted");
        if let Some(previous) = &previous {
            self.retiring.push(previous.fiber.clone());
        }
        (
            SlotChange {
                revision: self.revision,
                active: self.active.as_ref().map(|active| active.fiber.id()),
                retiring: previous.as_ref().map(|previous| previous.fiber.id()),
            },
            previous,
        )
    }
}
struct Inner {
    root: Context,
    owner: Option<PluginRunContext>,
    state: Mutex<State>,
}
impl Drop for Inner {
    fn drop(&mut self) {
        let state = self.state.get_mut().expect("service slot");
        if let Some(active) = &state.active {
            active.fiber.request_dispose();
        }
        for fiber in &state.retiring {
            fiber.request_dispose();
        }
    }
}
/// A hot-swappable *single service* route. Each candidate gets a private realm
/// for S, and must settle Active and publish S before the route can change.
/// A change commits routing, then retires the old provider asynchronously.
/// Existing ServiceLease pins keep the old provider's resources alive.
/// Multi-service package selection, trust and permissions remain host policy.
pub struct ServiceSlot<S: Service> {
    inner: Arc<Inner>,
    service: PhantomData<fn() -> S>,
}
impl<S: Service> Clone for ServiceSlot<S> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            service: PhantomData,
        }
    }
}
impl<S: Service> ServiceSlot<S> {
    pub fn new(root: Context) -> Self {
        Self {
            inner: Arc::new(Inner {
                root,
                owner: None,
                state: Mutex::default(),
            }),
            service: PhantomData,
        }
    }
    pub fn owned(scope: &PluginRunContext) -> Result<Self, GenerationClosed> {
        let slot = Self {
            inner: Arc::new(Inner {
                root: scope.context().clone(),
                owner: Some(scope.clone()),
                state: Mutex::default(),
            }),
            service: PhantomData,
        };
        let cleanup = slot.clone();
        scope.defer("service slot", move || async move {
            let reports = cleanup.close().await;
            let failed = reports.into_iter().any(|report| {
                report.is_err() || report.is_ok_and(|report| !report.cleanup_failures.is_empty())
            });
            if failed {
                Err(std::io::Error::other("service slot retirement failed"))
            } else {
                Ok(())
            }
        })?;
        Ok(slot)
    }
    fn check(state: &State, expected: u64) -> Result<(), SwapError> {
        if state.closing {
            return Err(SwapError::Closing);
        }
        if state.revision != expected {
            return Err(SwapError::Conflict {
                expected,
                actual: state.revision,
            });
        }
        Ok(())
    }
    fn reap(&self) {
        let retired = self.inner.state.lock().unwrap().retiring.clone();
        let complete: Vec<_> = retired
            .iter()
            .filter(|fiber| {
                fiber
                    .dispose_report()
                    .is_some_and(|report| report.cleanup_failures.is_empty())
            })
            .map(FiberHandle::id)
            .collect();
        let discarded = {
            let mut state = self.inner.state.lock().unwrap();
            let (discarded, retained): (Vec<_>, Vec<_>) = std::mem::take(&mut state.retiring)
                .into_iter()
                .partition(|fiber| complete.contains(&fiber.id()));
            state.retiring = retained;
            state.starting.retain(|pending| pending.pending());
            discarded
        };
        drop(discarded);
    }
    pub fn status(&self) -> SlotStatus {
        self.reap();
        let (revision, active, retiring, closing) = {
            let state = self.inner.state.lock().unwrap();
            (
                state.revision,
                state.active.as_ref().map(|active| active.fiber.clone()),
                state.retiring.clone(),
                state.closing,
            )
        };
        SlotStatus {
            revision,
            active: active.map(|fiber| fiber.state()),
            retiring: retiring.iter().map(FiberHandle::state).collect(),
            closing,
        }
    }
    pub fn lease(&self) -> Result<ServiceLease<S>, ServiceLookupError> {
        if self
            .inner
            .owner
            .as_ref()
            .is_some_and(PluginRunContext::is_closing)
        {
            return Err(ServiceLookupError::InactiveContext);
        }
        // Route selection and pin admission cannot straddle a route commit.
        // Native lease acquisition invokes no plugin callback or await.
        let state = self.inner.state.lock().unwrap();
        state
            .active
            .as_ref()
            .ok_or(ServiceLookupError::Missing { name: S::NAME })?
            .view
            .lease_visible::<S>()
    }
    pub async fn replace<P: Plugin>(
        &self,
        expected: u64,
        prepared: PreparedPlugin<P>,
    ) -> Result<SlotChange, SwapError> {
        self.reap();
        if self
            .inner
            .owner
            .as_ref()
            .is_some_and(PluginRunContext::is_closing)
        {
            return Err(SwapError::Closing);
        }
        let starting = Arc::new(Starting {
            stop: tokio::sync::watch::Sender::new(false),
            done: tokio::sync::watch::Sender::new(false),
            fiber: Mutex::new(None),
        });
        {
            let mut state = self.inner.state.lock().unwrap();
            Self::check(&state, expected)?;
            state.starting.retain(|pending| pending.pending());
            state.starting.push(starting.clone());
        }
        let startup = StartingGuard(starting.clone());
        let mut cancelled = starting.stop.subscribe();
        let realm = self.inner.root.new_realm::<S>();
        let view = self
            .inner
            .root
            .with_realm::<S>(realm)
            .expect("own service realm");
        let admitted = starting.clone();
        let owner = self
            .inner
            .owner
            .as_ref()
            .map(|owner| owner.with_realm::<S>(realm).expect("own service realm"));
        let mut admission = view.clone();
        if self.inner.owner.is_none() {
            admission.access = None;
        }
        let install = admission.spawn_child(prepared, move |fiber| {
            *admitted.fiber.lock().unwrap() = Some(fiber.clone());
            admitted.done.send_modify(|_| {});
            if let Some(owner) = &owner {
                drop(owner.register_owned_child(fiber.clone())?);
            }
            if *admitted.stop.borrow() {
                fiber.request_dispose();
            }
            Ok(fiber)
        });
        let fiber = tokio::select! {
            biased;
            _ = cancelled.wait_for(|cancelled| *cancelled) => return Err(SwapError::Closing),
            result = install => result?,
        };
        let mut candidate = crate::lifecycle::PendingAdoption(Some(fiber));
        let snapshot = candidate.0.as_ref().unwrap().state();
        if snapshot.state != FiberState::Active {
            return Err(SwapError::Candidate {
                state: snapshot.state,
                snapshot: Box::new(snapshot),
            });
        }
        // Validation pins are released before any possible await/retirement.
        drop(view.lease_visible::<S>()?);
        let (change, previous) = {
            let mut state = self.inner.state.lock().unwrap();
            if self
                .inner
                .owner
                .as_ref()
                .is_some_and(PluginRunContext::is_closing)
            {
                return Err(SwapError::Closing);
            }
            Self::check(&state, expected)?;
            let fiber = candidate.0.take().unwrap();
            starting.fiber.lock().unwrap().take();
            state.commit(Some(Active { view, fiber }))
        };
        drop(startup);
        if let Some(previous) = previous {
            previous.fiber.request_retire();
        }
        Ok(change)
    }
    pub fn disable(&self, expected: u64) -> Result<SlotChange, SwapError> {
        let (change, previous) = {
            let mut state = self.inner.state.lock().unwrap();
            Self::check(&state, expected)?;
            state.commit(None)
        };
        if let Some(previous) = previous {
            previous.fiber.request_retire();
        }
        Ok(change)
    }
    pub async fn close(&self) -> Vec<Result<DisposeReport, LifecycleError>> {
        let previous = {
            let mut state = self.inner.state.lock().unwrap();
            state.closing = true;
            let previous = state.active.take();
            if let Some(previous) = &previous {
                state.retiring.push(previous.fiber.clone());
            }
            previous
        };
        drop(previous);
        let starting = self.inner.state.lock().unwrap().starting.clone();
        for pending in &starting {
            pending.stop.send_replace(true);
        }
        let fibers = self.inner.state.lock().unwrap().retiring.clone();
        for fiber in &fibers {
            fiber.request_dispose();
        }
        let mut reports = Vec::new();
        for fiber in fibers {
            reports.push(fiber.dispose().await);
        }
        for pending in starting {
            let mut changed = pending.done.subscribe();
            loop {
                let finished = *changed.borrow_and_update();
                let fiber = pending.fiber.lock().unwrap().clone();
                if let Some(fiber) = fiber {
                    // Preserve the native wait graph, including a candidate
                    // trying to close its own slot from apply or a callback.
                    reports.push(fiber.dispose().await);
                    break;
                }
                if finished || changed.changed().await.is_err() {
                    break;
                }
            }
        }
        self.reap();
        reports
    }
}
