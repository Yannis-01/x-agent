//! 事件目录仅在 Runtime 同步区间内维护类型和监听索引。

use super::dispatch::{DispatchEntry, EventDispatch};
use super::{DispatchError, Event, Listener, ListenerKind, ListenerOptions, Routing, Scope};
use crate::effect::GenerationCancellation;
use crate::lifecycle::FiberId;
use crate::wait_graph::{WaitEdge, WaitNode};
use std::any::{Any, TypeId};
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

pub(crate) struct EventStore {
    root: Scope,
    names: HashMap<&'static str, TypeId>,
    by_name: HashMap<&'static str, BTreeMap<u64, Arc<RawListener>>>,
    sequence: u64,
}

impl Default for EventStore {
    fn default() -> Self {
        Self {
            root: Scope::root(),
            names: HashMap::new(),
            by_name: HashMap::new(),
            sequence: 0,
        }
    }
}

impl EventStore {
    pub(crate) fn root_scope(&self) -> Scope {
        self.root.clone()
    }

    pub(crate) fn child_scope(&self, scope: &Scope) -> Result<Scope, DispatchError> {
        self.validate_scope(scope)?;
        Ok(scope.child())
    }

    pub(crate) fn validate_scope(&self, scope: &Scope) -> Result<(), DispatchError> {
        if self.root.same_runtime(scope) {
            Ok(())
        } else {
            Err(DispatchError::ForeignScope)
        }
    }

    pub(crate) fn prepare<E: Event>(
        &mut self,
        scope: &Scope,
        owner: Option<FiberId>,
        generation: Option<GenerationCancellation>,
        options: ListenerOptions,
        listener: &Listener<E>,
    ) -> Result<StagedListener, DispatchError> {
        self.validate_scope(scope)?;
        let event_type = TypeId::of::<E>();
        self.validate_type(E::NAME, event_type)?;
        self.sequence = self
            .sequence
            .checked_add(1)
            .ok_or(DispatchError::SequenceExhausted)?;
        Ok(StagedListener(Arc::new(RawListener {
            occurrence: ListenerOccurrence(Arc::new(OccurrenceState {
                name: E::NAME,
                sequence: self.sequence,
                provenance: self.root.0.provenance.clone(),
                state: Mutex::new(Admission::default()),
                cancelled: Notify::new(),
                drained: Notify::new(),
            })),
            event_type,
            scope: (!options.global).then(|| scope.clone()),
            owner,
            generation,
            options,
            kind: listener.kind(),
            listener: Mutex::new(Some(Arc::new(listener.clone()))),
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
                return Err(DispatchError::ForeignScope);
            }
            if raw.occurrence.is_closed() {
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
            self.names.insert(occurrence.name, raw.event_type);
            self.by_name
                .entry(occurrence.name)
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
        let listener = self
            .by_name
            .get_mut(state.name)
            .and_then(|entries| entries.remove(&state.sequence));
        Some(RetiredListener {
            occurrence: occurrence.clone(),
            listener,
        })
    }

    pub(crate) fn dispatch<E: Event>(
        &self,
        routing: Routing,
    ) -> Result<EventDispatch<E>, DispatchError> {
        self.validate_type(E::NAME, TypeId::of::<E>())?;
        if let Routing::Scoped(scope) = &routing {
            self.validate_scope(scope)?;
        }
        let mut entries: Vec<_> = self
            .by_name
            .get(E::NAME)
            .into_iter()
            .flat_map(BTreeMap::values)
            .filter(|listener| listener.reachable(&routing))
            .map(|listener| DispatchEntry::new(listener.clone()))
            .collect();
        entries.sort_by(|left, right| {
            right
                .raw
                .options
                .priority
                .cmp(&left.raw.options.priority)
                .then_with(|| left.raw.sequence().cmp(&right.raw.sequence()))
        });
        Ok(EventDispatch(entries.into()))
    }
}

pub(crate) struct StagedListener(Arc<RawListener>);

impl StagedListener {
    pub(crate) fn occurrence(&self) -> ListenerOccurrence {
        self.0.occurrence.clone()
    }
}

pub(crate) struct RawListener {
    pub(super) occurrence: ListenerOccurrence,
    event_type: TypeId,
    scope: Option<Scope>,
    pub(super) owner: Option<FiberId>,
    pub(super) generation: Option<GenerationCancellation>,
    pub(super) options: ListenerOptions,
    pub(super) kind: ListenerKind,
    listener: Mutex<Option<Arc<dyn Any + Send + Sync>>>,
}

impl RawListener {
    /// 持有 occurrence 执行权后才能克隆回调。注销会等到执行权全部释放。
    pub(super) fn callback<E: Event>(&self) -> Arc<Listener<E>> {
        self.listener
            .lock()
            .expect("listener callback")
            .as_ref()
            .expect("claimed callback retained until drained")
            .clone()
            .downcast::<Listener<E>>()
            .expect("event name and listener type preflighted")
    }

    pub(super) fn sequence(&self) -> u64 {
        self.occurrence.0.sequence
    }

    fn reachable(&self, routing: &Routing) -> bool {
        match (&self.scope, routing) {
            (None, _) => true,
            (Some(scope), Routing::Scoped(target)) => scope.contains(target),
            _ => false,
        }
    }
}

struct OccurrenceState {
    name: &'static str,
    sequence: u64,
    provenance: Arc<()>,
    state: Mutex<Admission>,
    cancelled: Notify,
    drained: Notify,
}

#[derive(Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Prepared,
    Active,
    Closed,
}

#[derive(Default)]
struct Admission {
    phase: Phase,
    consumed: bool,
    callbacks: BTreeMap<usize, CallbackToken>,
}

#[derive(Clone)]
pub(crate) struct ListenerOccurrence(Arc<OccurrenceState>);

#[derive(Clone)]
struct CallbackToken(Arc<()>);

impl CallbackToken {
    fn id(&self) -> usize {
        Arc::as_ptr(&self.0) as usize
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

tokio::task_local! {
    static INVOKING_LISTENERS: Vec<Invocation>;
}

pub(crate) fn invoking_callback() -> Option<WaitNode> {
    INVOKING_LISTENERS
        .try_with(|listeners| listeners.last().map(|call| call.token.node()))
        .ok()
        .flatten()
}

impl ListenerOccurrence {
    fn activate(&self) -> bool {
        let mut state = self.0.state.lock().expect("listener admission");
        if state.phase != Phase::Prepared {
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
        if !self.is_closed() {
            notification.await;
        }
    }

    /// 检测嵌套处理链中的精确监听，防止回调等待自身退出。
    pub(crate) fn is_invoking(&self) -> bool {
        INVOKING_LISTENERS
            .try_with(|listeners| {
                listeners
                    .iter()
                    .any(|call| Arc::ptr_eq(&call.occurrence.0, &self.0))
            })
            .unwrap_or(false)
    }

    /// Once、撤回和活跃回调登记共用一个提交点。
    pub(super) fn claim(&self, once: bool) -> Option<CallbackClaim> {
        let mut state = self.0.state.lock().expect("listener admission");
        if state.phase != Phase::Active || state.consumed {
            return None;
        }
        state.consumed = once;
        let token = CallbackToken(Arc::new(()));
        state.callbacks.insert(token.id(), token.clone());
        Some(CallbackClaim(Invocation {
            occurrence: self.clone(),
            token,
        }))
    }
}

pub(super) struct CallbackClaim(Invocation);

impl CallbackClaim {
    pub(super) async fn invoke<F: Future>(&self, future: F) -> F::Output {
        // 每次调用有独立节点，允许可重入通知和同一监听的并行执行。
        let _wait = WaitEdge::mandatory(WaitNode::current(), self.0.token.node());
        let mut listeners = INVOKING_LISTENERS.try_with(Vec::clone).unwrap_or_default();
        listeners.push(self.0.clone());
        INVOKING_LISTENERS.scope(listeners, future).await
    }
}

impl Drop for CallbackClaim {
    fn drop(&mut self) {
        let inner = &self.0.occurrence.0;
        let drained = {
            let mut state = inner.state.lock().expect("listener admission");
            state.callbacks.remove(&self.0.token.id());
            state.phase == Phase::Closed && state.callbacks.is_empty()
        };
        if drained {
            inner.drained.notify_waiters();
        }
    }
}

pub(crate) struct RetiredListener {
    occurrence: ListenerOccurrence,
    listener: Option<Arc<RawListener>>,
}

impl RetiredListener {
    /// 撤回已在同步区间阻止新 claim，此处才唤醒已进入的回调并等待退出。
    pub(crate) async fn drain(self) {
        let state = &self.occurrence.0;
        let notification = state.drained.notified();
        let active: Vec<_> = state
            .state
            .lock()
            .expect("listener admission")
            .callbacks
            .values()
            .cloned()
            .collect();
        // 发布等待图关系后才唤醒回调，保留已取得执行权的资源退出屏障。
        let owner = WaitNode::current();
        let _waits: Vec<_> = active
            .iter()
            .map(|callback| WaitEdge::mandatory(owner, callback.node()))
            .collect();
        state.cancelled.notify_waiters();
        if !active.is_empty() {
            notification.await;
        }
        if let Some(listener) = self.listener {
            let callback = listener.listener.lock().expect("listener callback").take();
            drop(callback);
        }
    }
}
