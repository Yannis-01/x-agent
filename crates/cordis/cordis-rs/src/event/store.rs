//! 事件目录仅在 Runtime 同步区间内维护类型和监听索引。

use super::dispatch::{DispatchEntry, EventDispatch};
use super::policy::{
    AnyDispatchEvent, AnyDispatchPolicy, AnyDispatchRequest, DispatchCheckError, DispatchPolicy,
    DispatchRequest,
};
use super::policy::{AnyListenerEvent, AnyListenerPolicy, AnyListenerRegistration};
use super::{
    DispatchError, Event, EventRouting, EventScope, Listener, ListenerKind, ListenerOptions,
    ListenerPolicy, ListenerRegistration, ListenerRegistrationError,
};
use crate::effect::{GenerationCancellation, WeakEffectHandle};
use crate::lifecycle::FiberId;
use crate::wait_graph::{WaitEdge, WaitNode};
use std::any::{Any, TypeId};
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::Notify;

#[derive(Clone, Copy, Eq, PartialEq)]
enum ListenerIndex {
    Listeners,
    Policies,
    AnyDispatch,
    AnyRegistration,
}

pub(crate) struct EventStore {
    root: EventScope,
    names: HashMap<&'static str, TypeId>,
    by_name: HashMap<(&'static str, u64), BTreeMap<u64, Arc<RawListener>>>,
    policies: HashMap<(&'static str, u64), BTreeMap<u64, Arc<RawListener>>>,
    any_dispatch: BTreeMap<u64, Arc<RawListener>>,
    any_listener: BTreeMap<u64, Arc<RawListener>>,
    sequence: u64,
}

impl Default for EventStore {
    fn default() -> Self {
        Self {
            root: EventScope::root(),
            names: HashMap::new(),
            by_name: HashMap::new(),
            policies: HashMap::new(),
            any_dispatch: BTreeMap::new(),
            any_listener: BTreeMap::new(),
            sequence: 0,
        }
    }
}

impl EventStore {
    pub(crate) fn inventory(&self, namespace: u64) -> Vec<super::ListenerInfo> {
        let mut rows: Vec<_> = self
            .by_name
            .values()
            .chain(self.policies.values())
            .flat_map(|entries| entries.values())
            .chain(self.any_dispatch.values())
            .chain(self.any_listener.values())
            .filter(|entry| entry.occurrence.0.namespace == namespace && entry.available())
            .map(|entry| entry.info())
            .collect();
        rows.sort_by_key(|row| row.registration());
        rows
    }
    pub(crate) fn root_event_scope(&self) -> EventScope {
        self.root.clone()
    }

    pub(crate) fn new_child_event_scope(
        &self,
        scope: &EventScope,
    ) -> Result<EventScope, DispatchError> {
        self.validate_event_scope(scope)?;
        Ok(scope.child())
    }

    pub(crate) fn validate_event_scope(&self, scope: &EventScope) -> Result<(), DispatchError> {
        if self.root.same_runtime(scope) {
            Ok(())
        } else {
            Err(DispatchError::ForeignRuntime)
        }
    }

    pub(crate) fn prepare<E: Event>(
        &mut self,
        namespace: u64,
        scope: &EventScope,
        owner: Option<FiberId>,
        generation: Option<GenerationCancellation>,
        options: ListenerOptions,
        listener: &Listener<E>,
    ) -> Result<StagedListener, DispatchError> {
        self.prepare_registration::<E>(
            namespace,
            scope,
            owner,
            generation,
            options,
            listener.kind(),
            Arc::new(listener.clone()),
            ListenerIndex::Listeners,
        )
    }

    pub(crate) fn prepare_policy<E: Event>(
        &mut self,
        namespace: u64,
        scope: &EventScope,
        owner: FiberId,
        generation: GenerationCancellation,
        options: ListenerOptions,
        policy: &ListenerPolicy<E>,
    ) -> Result<StagedListener, DispatchError> {
        self.prepare_registration::<E>(
            namespace,
            scope,
            Some(owner),
            Some(generation),
            options,
            ListenerKind::RegistrationPolicy,
            Arc::new(policy.clone()),
            ListenerIndex::Policies,
        )
    }

    pub(crate) fn prepare_dispatch_policy<E: Event>(
        &mut self,
        namespace: u64,
        scope: &EventScope,
        owner: FiberId,
        generation: GenerationCancellation,
        options: ListenerOptions,
        policy: &DispatchPolicy<E>,
    ) -> Result<StagedListener, DispatchError> {
        self.prepare_registration::<E>(
            namespace,
            scope,
            Some(owner),
            Some(generation),
            options,
            ListenerKind::DispatchPolicy,
            Arc::new(policy.clone()),
            ListenerIndex::Policies,
        )
    }

    pub(crate) fn prepare_any_dispatch_policy(
        &mut self,
        namespace: u64,
        scope: &EventScope,
        owner: FiberId,
        generation: GenerationCancellation,
        options: ListenerOptions,
        policy: &AnyDispatchPolicy,
    ) -> Result<StagedListener, DispatchError> {
        self.prepare_registration::<AnyDispatchEvent>(
            namespace,
            scope,
            Some(owner),
            Some(generation),
            options,
            ListenerKind::AnyDispatchPolicy,
            Arc::new(policy.clone()),
            ListenerIndex::AnyDispatch,
        )
    }

    pub(crate) fn prepare_any_listener_policy(
        &mut self,
        namespace: u64,
        scope: &EventScope,
        owner: FiberId,
        generation: GenerationCancellation,
        options: ListenerOptions,
        policy: &AnyListenerPolicy,
    ) -> Result<StagedListener, DispatchError> {
        self.prepare_registration::<AnyListenerEvent>(
            namespace,
            scope,
            Some(owner),
            Some(generation),
            options,
            ListenerKind::AnyListenerPolicy,
            Arc::new(policy.clone()),
            ListenerIndex::AnyRegistration,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_registration<E: Event>(
        &mut self,
        namespace: u64,
        scope: &EventScope,
        owner: Option<FiberId>,
        generation: Option<GenerationCancellation>,
        options: ListenerOptions,
        kind: ListenerKind,
        callback: Arc<dyn Any + Send + Sync>,
        index: ListenerIndex,
    ) -> Result<StagedListener, DispatchError> {
        self.validate_event_scope(scope)?;
        let event_type = TypeId::of::<E>();
        if !matches!(
            index,
            ListenerIndex::AnyDispatch | ListenerIndex::AnyRegistration
        ) {
            self.validate_type(E::NAME, event_type)?;
        }
        self.sequence = self
            .sequence
            .checked_add(1)
            .ok_or(DispatchError::SequenceExhausted)?;
        Ok(StagedListener(Arc::new(RawListener {
            occurrence: ListenerOccurrence(Arc::new(OccurrenceState {
                name: E::NAME,
                namespace,
                sequence: self.sequence,
                provenance: self.root.0.provenance.clone(),
                state: Mutex::new(Admission::default()),
                cancelled: Notify::new(),
                drained: Notify::new(),
                cancel_requested: AtomicBool::new(false),
                once_cleanup: OnceLock::new(),
                admission: OnceLock::new(),
                index,
            })),
            event_type,
            scope: (!options.global).then(|| scope.clone()),
            owner,
            generation,
            options,
            kind,
            listener: Mutex::new(Some(callback)),
            context: None,
        })))
    }

    fn validate_type(&self, name: &'static str, type_id: TypeId) -> Result<(), DispatchError> {
        if name.trim().is_empty() {
            return Err(DispatchError::InvalidEventName);
        }
        if self.names.get(name).is_some_and(|known| *known != type_id) {
            return Err(DispatchError::EventTypeConflict(name));
        }
        Ok(())
    }

    pub(crate) fn preflight(&self, entries: &[&StagedListener]) -> Result<(), DispatchError> {
        let mut batch = HashMap::new();
        for entry in entries {
            let raw = &entry.0;
            let occurrence = &raw.occurrence.0;
            if !Arc::ptr_eq(&occurrence.provenance, &self.root.0.provenance) {
                return Err(DispatchError::ForeignRuntime);
            }
            if raw.occurrence.is_closed() {
                continue;
            }
            if matches!(
                occurrence.index,
                ListenerIndex::AnyDispatch | ListenerIndex::AnyRegistration
            ) {
                continue;
            }
            self.validate_type(occurrence.name, raw.event_type)?;
            if batch
                .insert(occurrence.name, raw.event_type)
                .is_some_and(|other| other != raw.event_type)
            {
                return Err(DispatchError::EventTypeConflict(occurrence.name));
            }
        }
        Ok(())
    }

    /// 返回已关闭候选，确保任意用户析构都可推迟到 Runtime 锁之外。
    pub(crate) fn publish(&mut self, entries: Vec<StagedListener>) -> Vec<StagedListener> {
        let mut discarded = Vec::new();
        for entry in entries {
            let raw = &entry.0;
            let occurrence = &raw.occurrence.0;
            if !raw.occurrence.activate() {
                discarded.push(entry);
                continue;
            }
            if occurrence.index == ListenerIndex::AnyDispatch {
                self.any_dispatch.insert(occurrence.sequence, entry.0);
                continue;
            }
            if occurrence.index == ListenerIndex::AnyRegistration {
                self.any_listener.insert(occurrence.sequence, entry.0);
                continue;
            }
            self.names.insert(occurrence.name, raw.event_type);
            let index = if occurrence.index == ListenerIndex::Policies {
                &mut self.policies
            } else {
                &mut self.by_name
            };
            index
                .entry((occurrence.name, occurrence.namespace))
                .or_default()
                .insert(occurrence.sequence, entry.0);
        }
        discarded
    }

    pub(crate) fn withdraw(&mut self, occurrence: &ListenerOccurrence) -> Option<RetiredListener> {
        let state = &occurrence.0;
        if !Arc::ptr_eq(&state.provenance, &self.root.0.provenance) || !occurrence.close() {
            return None;
        }
        if state.index == ListenerIndex::AnyDispatch {
            return Some(RetiredListener {
                occurrence: occurrence.clone(),
                listener: self.any_dispatch.remove(&state.sequence),
            });
        }
        if state.index == ListenerIndex::AnyRegistration {
            return Some(RetiredListener {
                occurrence: occurrence.clone(),
                listener: self.any_listener.remove(&state.sequence),
            });
        }
        let index = if state.index == ListenerIndex::Policies {
            &mut self.policies
        } else {
            &mut self.by_name
        };
        let listener = index
            .get_mut(&(state.name, state.namespace))
            .and_then(|entries| entries.remove(&state.sequence));
        Some(RetiredListener {
            occurrence: occurrence.clone(),
            listener,
        })
    }

    #[cfg(test)]
    pub(crate) fn dispatch<E: Event>(
        &self,
        routing: EventRouting,
    ) -> Result<EventDispatch<E>, DispatchError> {
        self.dispatch_with_local::<E>(0, routing, &[])
    }

    pub(crate) fn dispatch_with_local<E: Event>(
        &self,
        namespace: u64,
        routing: EventRouting,
        local: &[StagedListener],
    ) -> Result<EventDispatch<E>, DispatchError> {
        self.validate_type(E::NAME, TypeId::of::<E>())?;
        if let EventRouting::TargetAndAncestors(scope) | EventRouting::Subtree(scope) = &routing {
            self.validate_event_scope(scope)?;
        }
        let mut entries: Vec<_> = self
            .by_name
            .get(&(E::NAME, namespace))
            .into_iter()
            .flat_map(BTreeMap::values)
            .filter(|listener| listener.reachable(&routing) && listener.available())
            .map(|listener| DispatchEntry::new(listener.clone()))
            .collect();
        for entry in local {
            let raw = &entry.0;
            if raw.occurrence.0.index == ListenerIndex::Listeners
                && (raw.occurrence.0.name == E::NAME && raw.occurrence.0.namespace == namespace)
                && raw.available()
            {
                if raw.event_type != TypeId::of::<E>() {
                    return Err(DispatchError::EventTypeConflict(E::NAME));
                }
                if raw.reachable(&routing) {
                    entries.push(DispatchEntry::new(raw.clone()));
                }
            }
        }
        entries.sort_by(|left, right| left.raw.order(&right.raw));
        // A candidate may have been committed between the private and public snapshots.
        if !local.is_empty() {
            entries.dedup_by_key(|entry| entry.raw.sequence());
        }
        Ok(EventDispatch(entries.into(), None))
    }

    pub(crate) fn policies<E: Event>(
        &self,
        namespace: u64,
        scope: &EventScope,
        local: &[StagedListener],
    ) -> Result<Vec<Arc<RawListener>>, DispatchError> {
        self.validate_event_scope(scope)?;
        self.validate_type(E::NAME, TypeId::of::<E>())?;
        let routing = EventRouting::TargetAndAncestors(scope.clone());
        let mut policies: Vec<_> = self
            .policies
            .get(&(E::NAME, namespace))
            .into_iter()
            .flat_map(BTreeMap::values)
            .chain(
                self.any_listener
                    .values()
                    .filter(|entry| entry.occurrence.0.namespace == namespace),
            )
            .filter(|entry| {
                matches!(
                    entry.kind,
                    ListenerKind::RegistrationPolicy | ListenerKind::AnyListenerPolicy
                ) && entry.reachable(&routing)
                    && entry.available()
            })
            .cloned()
            .collect();
        for entry in local {
            let raw = &entry.0;
            let any = raw.occurrence.0.index == ListenerIndex::AnyRegistration
                && raw.occurrence.0.namespace == namespace;
            if (any
                || (raw.kind == ListenerKind::RegistrationPolicy
                    && (raw.occurrence.0.name == E::NAME
                        && raw.occurrence.0.namespace == namespace)))
                && raw.available()
                && raw.reachable(&routing)
            {
                if !any && raw.event_type != TypeId::of::<E>() {
                    return Err(DispatchError::EventTypeConflict(E::NAME));
                }
                policies.push(raw.clone());
            }
        }
        policies.sort_by(|left, right| left.order(right));
        if !local.is_empty() {
            policies.dedup_by_key(|entry| entry.sequence());
        }
        Ok(policies)
    }

    pub(crate) fn dispatch_policies<E: Event>(
        &self,
        namespace: u64,
        routing: &EventRouting,
        local: &[StagedListener],
    ) -> Result<Vec<Arc<RawListener>>, DispatchError> {
        self.validate_type(E::NAME, TypeId::of::<E>())?;
        if let EventRouting::TargetAndAncestors(scope) | EventRouting::Subtree(scope) = routing {
            self.validate_event_scope(scope)?;
        }
        let mut policies: Vec<_> = self
            .policies
            .get(&(E::NAME, namespace))
            .into_iter()
            .flat_map(BTreeMap::values)
            .chain(
                self.any_dispatch
                    .values()
                    .filter(|entry| entry.occurrence.0.namespace == namespace),
            )
            .filter(|entry| {
                matches!(
                    entry.kind,
                    ListenerKind::DispatchPolicy | ListenerKind::AnyDispatchPolicy
                ) && entry.reachable(routing)
                    && entry.available()
            })
            .cloned()
            .collect();
        for entry in local {
            let raw = &entry.0;
            let any = raw.occurrence.0.index == ListenerIndex::AnyDispatch
                && raw.occurrence.0.namespace == namespace;
            if (any
                || (raw.kind == ListenerKind::DispatchPolicy
                    && (raw.occurrence.0.name == E::NAME
                        && raw.occurrence.0.namespace == namespace)))
                && raw.available()
                && raw.reachable(routing)
            {
                if !any && raw.event_type != TypeId::of::<E>() {
                    return Err(DispatchError::EventTypeConflict(E::NAME));
                }
                policies.push(raw.clone());
            }
        }
        policies.sort_by(|left, right| left.order(right));
        if !local.is_empty() {
            policies.dedup_by_key(|entry| entry.sequence());
        }
        Ok(policies)
    }
}

#[derive(Clone)]
pub(crate) struct StagedListener(Arc<RawListener>);

impl StagedListener {
    pub(crate) fn make_local(&self) {
        let mut state = self
            .0
            .occurrence
            .0
            .state
            .lock()
            .expect("listener admission");
        assert!(state.phase == Phase::Prepared);
        state.phase = Phase::Local;
    }
    pub(crate) fn with_context(mut self, context: &crate::Context) -> Self {
        Arc::get_mut(&mut self.0)
            .expect("unpublished listener is unique")
            .context = Some(crate::context::WeakContext::new(context));
        self
    }
    pub(crate) fn occurrence(&self) -> ListenerOccurrence {
        self.0.occurrence.clone()
    }
}

pub(crate) struct RawListener {
    pub(super) occurrence: ListenerOccurrence,
    event_type: TypeId,
    scope: Option<EventScope>,
    pub(super) owner: Option<FiberId>,
    pub(super) generation: Option<GenerationCancellation>,
    pub(super) options: ListenerOptions,
    pub(super) kind: ListenerKind,
    listener: Mutex<Option<Arc<dyn Any + Send + Sync>>>,
    pub(super) context: Option<crate::context::WeakContext>,
}

enum CheckFailure {
    Recursive,
    WrongRequest,
    Panicked,
    Rejected(super::CallbackError),
}

impl CheckFailure {
    fn dispatch(self) -> DispatchCheckError {
        match self {
            Self::Recursive => DispatchCheckError::Recursive,
            Self::WrongRequest => DispatchCheckError::WrongRequest,
            Self::Panicked => DispatchCheckError::Panicked,
            Self::Rejected(error) => DispatchCheckError::Rejected(error),
        }
    }

    fn registration(self) -> ListenerRegistrationError {
        match self {
            Self::Recursive => ListenerRegistrationError::Recursive,
            Self::WrongRequest => ListenerRegistrationError::WrongRequest,
            Self::Panicked => ListenerRegistrationError::Panicked,
            Self::Rejected(error) => ListenerRegistrationError::Rejected(error),
        }
    }
}

impl RawListener {
    pub(crate) fn check_any_dispatch(
        &self,
        request: AnyDispatchRequest,
    ) -> Result<AnyDispatchRequest, DispatchCheckError> {
        self.check_policy(request, AnyDispatchRequest::seal, AnyDispatchPolicy::run)
            .map_err(CheckFailure::dispatch)
    }
    pub(crate) fn check_dispatch<E: Event>(
        &self,
        request: DispatchRequest<E>,
    ) -> Result<DispatchRequest<E>, DispatchCheckError> {
        self.check_policy(
            request,
            DispatchRequest::<E>::seal,
            DispatchPolicy::<E>::run,
        )
        .map_err(CheckFailure::dispatch)
    }

    fn check_policy<P: Any + Send + Sync, R>(
        &self,
        request: R,
        seal: impl Fn(&R) -> Arc<()>,
        run: impl FnOnce(&P, R) -> Result<R, super::CallbackError>,
    ) -> Result<R, CheckFailure> {
        let Some(claim) = self.claim() else {
            return Ok(request);
        };
        // Retired/consumed checks are absent from this invocation. Test
        // recursion only after admission; a stale snapshot is not a live hook.
        if self.occurrence.is_invoking() {
            return Err(CheckFailure::Recursive);
        }
        let policy = self.value::<P>();
        let original = seal(&request);
        crate::panic_boundary::run(|| {
            claim.invoke_sync(|| {
                let invoke = || {
                    let checked = run(&policy, request).map_err(CheckFailure::Rejected)?;
                    if !Arc::ptr_eq(&original, &seal(&checked)) {
                        drop(checked);
                        return Err(CheckFailure::WrongRequest);
                    }
                    Ok(checked)
                };
                match self.owner {
                    Some(owner) => crate::lifecycle::in_fiber_sync(owner, invoke),
                    None => invoke(),
                }
            })
        })
        .map_err(|_| CheckFailure::Panicked)?
    }
    fn order(&self, other: &Self) -> std::cmp::Ordering {
        other
            .options
            .priority
            .cmp(&self.options.priority)
            .then_with(|| other.options.prepend.cmp(&self.options.prepend))
            .then_with(|| {
                if self.options.prepend {
                    other.sequence().cmp(&self.sequence())
                } else {
                    self.sequence().cmp(&other.sequence())
                }
            })
    }

    pub(super) fn claim(&self) -> Option<CallbackClaim> {
        if self
            .generation
            .as_ref()
            .is_some_and(|generation| generation.is_sealed())
        {
            return None;
        }
        let claim = self.occurrence.claim(self.options.once)?;
        if self
            .generation
            .as_ref()
            .is_some_and(|generation| generation.is_sealed())
        {
            return None;
        }
        Some(claim)
    }

    pub(crate) fn apply_policy<E: Event>(
        &self,
        registration: ListenerRegistration<E>,
    ) -> Result<ListenerRegistration<E>, ListenerRegistrationError> {
        if self.kind == ListenerKind::AnyListenerPolicy {
            return self
                .apply_any_listener_policy(AnyListenerRegistration::from_typed(registration))
                .and_then(AnyListenerRegistration::into_typed::<E>);
        }
        self.check_policy(
            registration,
            ListenerRegistration::<E>::seal,
            ListenerPolicy::<E>::run,
        )
        .map_err(CheckFailure::registration)
    }

    fn apply_any_listener_policy(
        &self,
        request: AnyListenerRegistration,
    ) -> Result<AnyListenerRegistration, ListenerRegistrationError> {
        self.check_policy(
            request,
            AnyListenerRegistration::seal,
            AnyListenerPolicy::run,
        )
        .map_err(CheckFailure::registration)
    }
    pub(super) fn info(&self) -> super::ListenerInfo {
        super::ListenerInfo {
            event_name: self.occurrence.0.name,
            registration: self.sequence(),
            owner: self.owner,
            scope: self.scope.clone(),
            kind: self.kind,
            options: self.options,
            context: self.context.clone(),
        }
    }
    fn available(&self) -> bool {
        let state = self.occurrence.0.state.lock().expect("listener admission");
        matches!(state.phase, Phase::Active | Phase::Local)
            && !state.consumed
            && self
                .generation
                .as_ref()
                .is_none_or(|generation| !generation.is_sealed())
    }
    /// 持有 occurrence 执行权后才能克隆回调。注销会等到执行权全部释放。
    pub(super) fn callback<E: Event>(&self) -> Arc<Listener<E>> {
        self.value::<Listener<E>>()
    }
    fn value<T: Any + Send + Sync>(&self) -> Arc<T> {
        self.listener
            .lock()
            .expect("listener callback")
            .as_ref()
            .expect("claimed callback retained until drained")
            .clone()
            .downcast::<T>()
            .expect("event name and listener type preflighted")
    }

    pub(super) fn sequence(&self) -> u64 {
        self.occurrence.0.sequence
    }

    fn reachable(&self, routing: &EventRouting) -> bool {
        match (&self.scope, routing) {
            (_, EventRouting::Broadcast) => true,
            (None, _) => true,
            (Some(scope), EventRouting::TargetAndAncestors(target)) => scope.contains(target),
            (Some(scope), EventRouting::Subtree(target)) => target.contains(scope),
            _ => false,
        }
    }
}

struct OccurrenceState {
    name: &'static str,
    namespace: u64,
    sequence: u64,
    provenance: Arc<()>,
    state: Mutex<Admission>,
    cancelled: Notify,
    drained: Notify,
    cancel_requested: AtomicBool,
    once_cleanup: OnceLock<WeakEffectHandle>,
    admission: OnceLock<WeakEffectHandle>,
    index: ListenerIndex,
}

#[derive(Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Prepared,
    Local,
    Active,
    Closed,
}

#[derive(Default)]
struct Admission {
    phase: Phase,
    consumed: bool,
    callbacks: BTreeMap<u64, CallbackToken>,
}
impl Admission {
    fn begin(&mut self, once: bool) -> bool {
        if !matches!(self.phase, Phase::Active | Phase::Local) || self.consumed {
            return false;
        }
        self.consumed = once;
        true
    }
}

#[derive(Clone)]
pub(crate) struct ListenerOccurrence(Arc<OccurrenceState>);

static NEXT_CALLBACK: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy)]
struct CallbackToken(u64);

impl CallbackToken {
    fn id(&self) -> u64 {
        self.0
    }

    fn node(&self) -> WaitNode {
        WaitNode::Callback(self.id())
    }
}

#[derive(Clone)]
struct Invocation {
    occurrence: ListenerOccurrence,
    token: CallbackToken,
}

impl ListenerOccurrence {
    pub(crate) fn bind_admission(&self, cleanup: WeakEffectHandle) {
        let _ = self.0.admission.set(cleanup);
    }
    pub(crate) fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
    pub(crate) fn release_once_with(&self, cleanup: WeakEffectHandle) {
        let _ = self.0.once_cleanup.set(cleanup);
        // A newly published listener can finish on another thread before listen
        // returns its handle. Installing the hook must also observe that case.
        let finished = {
            let state = self.0.state.lock().expect("listener admission");
            state.consumed && state.callbacks.is_empty()
        };
        if finished && let Some(cleanup) = self.0.once_cleanup.get() {
            cleanup.request_dispose();
        }
    }
    fn activate(&self) -> bool {
        let mut state = self.0.state.lock().expect("listener admission");
        if !matches!(state.phase, Phase::Prepared | Phase::Local) {
            return false;
        }
        state.phase = Phase::Active;
        true
    }

    fn close(&self) -> bool {
        let mut state = self.0.state.lock().expect("listener admission");
        if state.phase == Phase::Closed {
            return false;
        }
        state.phase = Phase::Closed;
        true
    }

    pub(super) fn is_closed(&self) -> bool {
        self.0.state.lock().expect("listener admission").phase == Phase::Closed
    }

    pub(super) async fn cancelled(&self) {
        let notification = self.0.cancelled.notified();
        tokio::pin!(notification);
        notification.as_mut().enable();
        if !self.is_cancelled() {
            notification.await;
        }
    }
    pub(super) fn is_cancelled(&self) -> bool {
        self.0.cancel_requested.load(Ordering::Acquire)
    }
    pub(crate) async fn drain_gracefully(&self) {
        self.drain_calls(false).await;
    }
    async fn drain_calls(&self, cancel: bool) {
        let state = &self.0;
        let notification = state.drained.notified();
        tokio::pin!(notification);
        notification.as_mut().enable();
        let active: Vec<_> = state
            .state
            .lock()
            .expect("listener admission")
            .callbacks
            .values()
            .cloned()
            .collect();
        let _waits: Vec<_> = active
            .iter()
            .map(|callback| WaitEdge::mandatory(WaitNode::current(), callback.node()))
            .collect();
        if cancel {
            state.cancel_requested.store(true, Ordering::Release);
            state.cancelled.notify_waiters();
        }
        if !active.is_empty() {
            notification.await;
        }
    }

    /// 检测嵌套处理链中的精确监听，防止回调等待自身退出。
    pub(crate) fn is_invoking(&self) -> bool {
        crate::execution::contains_callback(self)
    }

    /// Once、撤回和活跃回调登记共用一个提交点。
    pub(super) fn claim(&self, once: bool) -> Option<CallbackClaim> {
        match self.0.admission.get() {
            Some(effect) => effect.while_active(|| self.claim_active(once)).flatten(),
            None => self.claim_active(once),
        }
    }

    fn claim_active(&self, once: bool) -> Option<CallbackClaim> {
        let mut state = self.0.state.lock().expect("listener admission");
        if !state.begin(once) {
            return None;
        }
        let token = CallbackToken(
            NEXT_CALLBACK
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
                    value.checked_add(1)
                })
                .expect("callback identity exhausted"),
        );
        state.callbacks.insert(token.id(), token);
        Some(CallbackClaim(Invocation {
            occurrence: self.clone(),
            token,
        }))
    }
}

#[cfg(all(test, feature = "loom-tests"))]
#[path = "../../tests/unit/event/admission_models.rs"]
mod admission_models;

pub(super) struct CallbackClaim(Invocation);

impl CallbackClaim {
    pub(super) fn node(&self) -> WaitNode {
        self.0.token.node()
    }
    pub(super) fn consume_once(&self) {
        self.0
            .occurrence
            .0
            .state
            .lock()
            .expect("listener admission")
            .consumed = true;
    }
    pub(super) fn invoke_sync<T>(&self, callback: impl FnOnce() -> T) -> T {
        let _wait = WaitEdge::mandatory(WaitNode::current(), self.0.token.node());
        crate::execution::in_callback_sync(self.0.token.node(), self.0.occurrence.clone(), callback)
    }
    pub(super) async fn invoke<F: Future>(&self, future: F) -> F::Output {
        // 每次调用有独立节点，允许可重入通知和同一监听的并行执行。
        let _wait = WaitEdge::mandatory(WaitNode::current(), self.0.token.node());
        crate::execution::in_callback(self.0.token.node(), self.0.occurrence.clone(), future).await
    }
}

impl Drop for CallbackClaim {
    fn drop(&mut self) {
        let inner = &self.0.occurrence.0;
        let (drained, once_finished) = {
            let mut state = inner.state.lock().expect("listener admission");
            state.callbacks.remove(&self.0.token.id());
            let empty = state.callbacks.is_empty();
            (
                state.phase == Phase::Closed && empty,
                state.consumed && empty,
            )
        };
        if drained {
            inner.drained.notify_waiters();
        }
        // Cleanup starts after the last invocation releases its callback. In
        // particular, once does not cancel its own still-running async body.
        if once_finished && let Some(cleanup) = inner.once_cleanup.get() {
            cleanup.request_dispose();
        }
    }
}

pub(crate) struct RetiredListener {
    occurrence: ListenerOccurrence,
    listener: Option<Arc<RawListener>>,
}

impl RetiredListener {
    pub(crate) fn with_staged(mut self, staged: Option<&StagedListener>) -> Self {
        if self.listener.is_none() {
            self.listener = staged.map(|staged| staged.0.clone());
        }
        self
    }
    /// Revoke invocation cancellation only after its wait edges are registered.
    pub(crate) async fn drain(self) {
        self.occurrence.drain_calls(true).await;
        if let Some(listener) = self.listener {
            let callback = listener.listener.lock().expect("listener callback").take();
            drop(callback);
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/event/once_cleanup.rs"]
mod once_cleanup;

#[cfg(test)]
#[path = "../../tests/unit/event/local_publication.rs"]
mod local_publication;
