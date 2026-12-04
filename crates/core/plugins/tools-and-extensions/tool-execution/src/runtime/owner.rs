//! Finite ownership for actual callbacks, shared across provider remounts.
use core_contracts::CancellationToken;
use observability_service_contracts::RecordedNotificationRejection;
use std::{
    collections::BTreeMap,
    num::NonZeroUsize,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{runtime::Handle, sync::Notify};
use tool_execution_contracts::{
    ToolAfterRegistration, ToolAuthorityVerifier, ToolExecutionRegistration, ToolPolicyId,
    ToolRegistration, ToolRuntimeError,
};

/// Generic mechanism limits. No product modes or tool-specific thresholds.
#[derive(Clone, Debug)]
pub struct ToolRuntimeLimits {
    pub max_active: NonZeroUsize,
    /// Each notification phase is independently bounded by N: at most N
    /// synchronous prefixes and N retained asynchronous tails. A prefix owns its
    /// real callback before polling and transfers its permit atomically to a
    /// tail; full tails never consume the synchronous terminal-attempt budget.
    pub max_notification_tasks: NonZeroUsize,
    pub max_registrations: NonZeroUsize,
    pub max_before_policies: NonZeroUsize,
    /// Independently attached guards; definition callbacks remain part of the
    /// immutable target definition and do not occupy this registration table.
    pub max_guards: NonZeroUsize,
    pub max_ask_handlers: NonZeroUsize,
    pub max_execution_extensions: NonZeroUsize,
    /// One slot per real around/delegate effect or owned after step. An after
    /// step holds actors for native read-only frames and its one typed producer;
    /// retained presentation requests do not retain this slot.
    pub max_execution_tasks: NonZeroUsize,
    pub max_input_rewriters: NonZeroUsize,
    pub max_after_policies: NonZeroUsize,
    pub max_after_value_bytes: NonZeroUsize,
    pub max_context_entries: NonZeroUsize,
    pub max_context_bytes: NonZeroUsize,
    pub governance_timeout: Duration,
    /// Maximum independently throttled channels per actual invocation.
    pub max_progress_channels: NonZeroUsize,
    /// UTF-8 bytes of an opaque, uninterpreted channel identifier.
    pub max_progress_channel_bytes: NonZeroUsize,
    /// Serialized JSON bytes per complete progress delta.
    pub max_progress_delta_bytes: NonZeroUsize,
    /// Complete tail values are evicted rather than splitting JSON bytes.
    pub max_progress_tail_bytes: NonZeroUsize,
    pub max_progress_tail_entries: NonZeroUsize,
    /// Each channel emits its first report, then coalesces independently.
    pub progress_interval: Duration,
    pub max_error_bytes: NonZeroUsize,
    pub max_schema_bytes: NonZeroUsize,
    pub max_schema_cache_entries: NonZeroUsize,
    pub max_schema_cache_bytes: NonZeroUsize,
    pub max_input_bytes: NonZeroUsize,
    pub max_json_depth: NonZeroUsize,
    pub cancellation_poll: Duration,
    pub retirement_timeout: Duration,
    pub notification_timeout: Duration,
}
/// Production baseline: the regression fixture values with process-grade
/// governance, retirement and notification deadlines.
impl Default for ToolRuntimeLimits {
    fn default() -> Self {
        let n = |v| NonZeroUsize::new(v).expect("nonzero limit");
        Self {
            max_active: n(64),
            max_notification_tasks: n(4),
            max_registrations: n(64),
            max_before_policies: n(32),
            max_guards: n(32),
            max_ask_handlers: n(32),
            max_execution_extensions: n(32),
            max_execution_tasks: n(64),
            max_input_rewriters: n(32),
            max_after_policies: n(32),
            max_after_value_bytes: n(4 * 1024 * 1024),
            max_context_entries: n(16),
            max_context_bytes: n(4096),
            governance_timeout: Duration::from_secs(30),
            max_progress_channels: n(8),
            max_progress_channel_bytes: n(64),
            max_progress_delta_bytes: n(1024),
            max_progress_tail_bytes: n(4096),
            max_progress_tail_entries: n(8),
            progress_interval: Duration::from_millis(20),
            max_error_bytes: n(128),
            max_schema_bytes: n(4096),
            max_schema_cache_entries: n(32),
            max_schema_cache_bytes: n(262_144),
            max_input_bytes: n(4096),
            max_json_depth: n(32),
            cancellation_poll: Duration::from_millis(50),
            retirement_timeout: Duration::from_secs(10),
            notification_timeout: Duration::from_secs(5),
        }
    }
}
impl ToolRuntimeLimits {
    pub fn validate(&self) -> Result<(), ToolRuntimeError> {
        if self.max_notification_tasks.get().checked_mul(2).is_none()
            || self.max_progress_delta_bytes > self.max_progress_tail_bytes
            || self
                .max_progress_channels
                .get()
                .checked_mul(self.max_progress_channel_bytes.get())
                .is_none()
            || self
                .max_progress_channels
                .get()
                .checked_mul(self.max_progress_tail_bytes.get())
                .is_none()
            || self
                .max_progress_channels
                .get()
                .checked_mul(self.max_progress_tail_entries.get())
                .is_none()
            || self.max_after_policies.get() > u32::MAX as usize
            || self
                .governance_timeout
                .checked_mul(self.max_after_policies.get() as u32)
                .and_then(|d| Instant::now().checked_add(d))
                .is_none()
            || self.max_json_depth.get() > 128
            || [
                self.cancellation_poll,
                self.retirement_timeout,
                self.notification_timeout,
                self.governance_timeout,
                self.progress_interval,
            ]
            .iter()
            .any(|duration| duration.is_zero() || Instant::now().checked_add(*duration).is_none())
        {
            return Err(ToolRuntimeError::InvalidDefinition { detail: "runtime limits require bounded notification ownership and progress, supported JSON depth (1..=128), and finite positive durations".into() });
        }
        Ok(())
    }
}

struct Active {
    generation: Arc<()>,
    signal: CancellationToken,
    owner: Arc<()>,
    worker_completed: bool,
    admitted_registration: Option<ToolRegistration>,
}

struct CurrentOwner {
    host: Weak<HostInner>,
    owner: Arc<()>,
}
tokio::task_local! {
    static CURRENT_OWNER: CurrentOwner;
}
/// Physical callback ownership only. This scope supplies no caller identity,
/// access policy or diagnostic parent, and is never inferred from model data.
pub(super) async fn in_call_owner<F: std::future::Future>(
    host: Weak<HostInner>,
    owner: Arc<()>,
    future: F,
) -> F::Output {
    CURRENT_OWNER
        .scope(CurrentOwner { host, owner }, future)
        .await
}
pub(super) struct RegistrationAdmission<'a> {
    pub(super) host: &'a HostInner,
    pub(super) owner: &'a Arc<()>,
}
impl RegistrationAdmission<'_> {
    /// Called under the Registry gate. The only nested operation acquires Host
    /// state and records exact metadata; no callbacks/SDK/writer run here.
    pub(super) fn bind(&self, registration: &ToolRegistration) -> Result<(), ToolRuntimeError> {
        let mut state = self
            .host
            .state
            .lock()
            .map_err(|_| ToolRuntimeError::Unavailable)?;
        if state.closed {
            return Err(ToolRuntimeError::Unavailable);
        }
        let active = state
            .active
            .values_mut()
            .find(|active| Arc::ptr_eq(&active.owner, self.owner) && !active.worker_completed)
            .ok_or(ToolRuntimeError::Unavailable)?;
        match &active.admitted_registration {
            Some(previous) if previous != registration => {
                return Err(ToolRuntimeError::InvalidPreparation);
            }
            _ => active.admitted_registration = Some(registration.clone()),
        }
        Ok(())
    }
}
#[derive(Clone, PartialEq, Eq)]
pub(super) enum EffectRegistration {
    Execution(ToolExecutionRegistration),
    After(ToolAfterRegistration),
    /// One public around/delegate callback with no registered producer.
    Callback(Arc<()>),
}
struct ExecutionTask {
    generation: Arc<()>,
    owner: Arc<()>,
    registration: EffectRegistration,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum NotificationPhase {
    Prefix,
    Tail,
}
struct NotificationOwner {
    generation: Arc<()>,
    phase: NotificationPhase,
}
#[derive(Default)]
struct State {
    next: u64,
    closed: bool,
    active: BTreeMap<u64, Active>,
    notifications: BTreeMap<u64, NotificationOwner>,
    execution_tasks: BTreeMap<u64, ExecutionTask>,
}
pub(crate) struct HostInner {
    pub(crate) diagnostics: super::diagnostics::Diagnostics,
    pub(crate) authority: ToolAuthorityVerifier,
    pub(super) limits: ToolRuntimeLimits,
    pub(super) required_before: Vec<ToolPolicyId>,
    pub(super) required_after: Vec<ToolPolicyId>,
    pub(super) executor: Handle,
    state: Mutex<State>,
    changed: Notify,
}

/// Explicit process-local owner for bounded Runtime work. Reuse this same host
/// across remounts: timed-out retiring callbacks retain their actual slots.
/// Dropping the host requests cooperative cancellation; it never claims that
/// dropping or aborting an arbitrary callback future proves external cleanup.
pub struct ToolRuntimeHost {
    pub(crate) inner: Arc<HostInner>,
}
impl ToolRuntimeHost {
    /// Configure mandatory policy identities before publishing this host. An
    /// active/shared host cannot be reconfigured underneath admitted calls.
    pub fn with_required_before(
        mut self,
        required: Vec<ToolPolicyId>,
    ) -> Result<Self, ToolRuntimeError> {
        if required.len() > self.inner.limits.max_before_policies.get() {
            return Err(ToolRuntimeError::InvalidDefinition {
                detail: "too many required before policies".into(),
            });
        }
        Arc::get_mut(&mut self.inner)
            .ok_or(ToolRuntimeError::Unavailable)?
            .required_before = required;
        Ok(self)
    }
    /// Required settlement producers are checked before real execution admission.
    pub fn with_required_after(
        mut self,
        required: Vec<ToolPolicyId>,
    ) -> Result<Self, ToolRuntimeError> {
        if required.len() > self.inner.limits.max_after_policies.get() {
            return Err(ToolRuntimeError::InvalidDefinition {
                detail: "too many required after policies".into(),
            });
        }
        Arc::get_mut(&mut self.inner)
            .ok_or(ToolRuntimeError::Unavailable)?
            .required_after = required;
        Ok(self)
    }
    /// Supply the formal writer retained by trusted process assembly. Recording
    /// refusal/closure affects diagnostics only, never callback authorization or
    /// results. The recording owner has its own explicit lifecycle.
    pub fn new(
        authority: ToolAuthorityVerifier,
        limits: ToolRuntimeLimits,
        executor: Handle,
        recorder: observability_service_contracts::OperationRecorder,
    ) -> Result<Self, ToolRuntimeError> {
        limits.validate()?;
        Ok(Self {
            inner: Arc::new(HostInner {
                diagnostics: super::diagnostics::Diagnostics::new(recorder),
                authority,
                limits,
                required_before: Vec::new(),
                required_after: Vec::new(),
                executor,
                state: Mutex::new(State::default()),
                changed: Notify::new(),
            }),
        })
    }
    pub fn active_calls(&self) -> usize {
        self.inner
            .state
            .lock()
            .map(|state| state.active.len())
            .unwrap_or(self.inner.limits.max_active.get())
    }
    /// Actual prefixes and tails, including work whose retirement timed out.
    /// The total is bounded by twice `max_notification_tasks`.
    pub fn active_notifications(&self) -> usize {
        self.inner
            .state
            .lock()
            .map(|state| state.notifications.len())
            .unwrap_or_else(|_| {
                self.inner
                    .limits
                    .max_notification_tasks
                    .get()
                    .saturating_mul(2)
            })
    }
    pub fn active_execution_tasks(&self) -> usize {
        self.inner
            .state
            .lock()
            .map(|state| state.execution_tasks.len())
            .unwrap_or(self.inner.limits.max_execution_tasks.get())
    }
}
impl Drop for ToolRuntimeHost {
    fn drop(&mut self) {
        if let Ok(mut state) = self.inner.state.lock() {
            state.closed = true;
            for active in state.active.values() {
                active.signal.cancel();
            }
        }
        self.inner.changed.notify_waiters();
    }
}
impl HostInner {
    pub(super) fn snapshot_into(&self, span: &super::diagnostics::Span) {
        // Observation never adds a wait on Runtime state. A contended sample
        // is omitted instead of manufacturing a zero remaining count.
        let snapshot = self.state.try_lock().ok().map(|state| {
            observability_service_contracts::OperationFact::ResourceSnapshot {
                calls: state.active.len() as u64,
                effects: state.execution_tasks.len() as u64,
                notifications: state.notifications.len() as u64,
            }
        });
        if let Some(fact) = snapshot {
            span.fact(fact);
        }
    }
    fn record_resource(
        &self,
        kind: observability_service_contracts::RuntimeResourceKind,
        outcome: observability_service_contracts::OperationOutcome,
    ) {
        let span = self
            .diagnostics
            .root(observability_service_contracts::OperationKind::ResourceChange(kind));
        self.snapshot_into(&span);
        span.outcome(outcome);
    }
    pub(super) fn reserve_notification_prefix(
        self: &Arc<Self>,
        generation: Arc<()>,
        sealed: &AtomicBool,
    ) -> Result<NotificationPermit, RecordedNotificationRejection> {
        self.reserve_notification_inner(generation, sealed, false, NotificationPhase::Prefix)
    }
    /// An already committed terminal registry change may be observed during
    /// closure. Regular notices are sealed before the generation drain starts.
    pub(super) fn reserve_committed_notification(
        self: &Arc<Self>,
        generation: Arc<()>,
        sealed: &AtomicBool,
        terminal: bool,
    ) -> Result<NotificationPermit, RecordedNotificationRejection> {
        self.reserve_notification_inner(generation, sealed, terminal, NotificationPhase::Tail)
    }
    fn reserve_notification_inner(
        self: &Arc<Self>,
        generation: Arc<()>,
        sealed: &AtomicBool,
        terminal: bool,
        phase: NotificationPhase,
    ) -> Result<NotificationPermit, RecordedNotificationRejection> {
        let result = (|| {
            let mut state = self
                .state
                .lock()
                .map_err(|_| RecordedNotificationRejection::Unavailable)?;
            let closed = !terminal && (state.closed || sealed.load(Ordering::Acquire));
            let occupied = state
                .notifications
                .values()
                .filter(|owner| owner.phase == phase)
                .count();
            if closed {
                return Err(RecordedNotificationRejection::Closed);
            }
            if occupied >= self.limits.max_notification_tasks.get() {
                return Err(RecordedNotificationRejection::Capacity);
            }
            let id = state
                .next
                .checked_add(1)
                .ok_or(RecordedNotificationRejection::Exhausted)?;
            state.next = id;
            state
                .notifications
                .insert(id, NotificationOwner { generation, phase });
            Ok(NotificationPermit {
                host: self.clone(),
                id,
            })
        })();
        self.record_resource(
            observability_service_contracts::RuntimeResourceKind::Notification,
            if result.is_ok() {
                observability_service_contracts::OperationOutcome::Success
            } else {
                observability_service_contracts::OperationOutcome::Error(
                    observability_service_contracts::OperationErrorClass::Unavailable,
                )
            },
        );
        result
    }
    pub(super) fn reserve(
        self: &Arc<Self>,
        generation: Arc<()>,
        signal: CancellationToken,
        owner: Arc<()>,
    ) -> Result<ActivePermit, ToolRuntimeError> {
        let result = (|| {
            let mut state = self
                .state
                .lock()
                .map_err(|_| ToolRuntimeError::Unavailable)?;
            if state.closed || state.active.len() >= self.limits.max_active.get() {
                return Err(ToolRuntimeError::Unavailable);
            }
            let id = state
                .next
                .checked_add(1)
                .ok_or(ToolRuntimeError::Unavailable)?;
            state.next = id;
            state.active.insert(
                id,
                Active {
                    generation,
                    signal,
                    owner,
                    worker_completed: false,
                    admitted_registration: None,
                },
            );
            Ok(ActivePermit {
                host: self.clone(),
                id,
            })
        })();
        self.record_resource(
            observability_service_contracts::RuntimeResourceKind::Call,
            result
                .as_ref()
                .map_or_else(super::diagnostics::error_outcome, |_| {
                    observability_service_contracts::OperationOutcome::Success
                }),
        );
        result
    }
    pub(super) fn is_closed(&self) -> bool {
        self.state.lock().map(|state| state.closed).unwrap_or(true)
    }
    pub(super) async fn drain_registration(
        &self,
        registration: &ToolRegistration,
    ) -> Result<(), ToolRuntimeError> {
        let observation = self
            .diagnostics
            .root(observability_service_contracts::OperationKind::Drain);
        self.snapshot_into(&observation);
        let result = async {
            let wait = async {
                loop {
                    let changed = self.changed.notified();
                    tokio::pin!(changed);
                    changed.as_mut().enable();
                    let remaining = {
                        let state = self
                            .state
                            .lock()
                            .map_err(|_| ToolRuntimeError::Unavailable)?;
                        let matching = |active: &Active| {
                            active.admitted_registration.as_ref() == Some(registration)
                        };
                        let self_wait = CURRENT_OWNER
                            .try_with(|current| {
                                std::ptr::eq(current.host.as_ptr(), self)
                                    && state.active.values().any(|active| {
                                        Arc::ptr_eq(&active.owner, &current.owner)
                                            && matching(active)
                                    })
                            })
                            .unwrap_or(false);
                        if self_wait {
                            return Err(ToolRuntimeError::RecursiveWait);
                        }
                        state.active.values().any(matching)
                    };
                    if !remaining {
                        return Ok(());
                    }
                    changed.await;
                }
            };
            tokio::time::timeout(self.limits.retirement_timeout, wait)
                .await
                .map_err(|_| ToolRuntimeError::Timeout)?
        }
        .await;
        self.snapshot_into(&observation);
        observation.result(result)
    }
    /// Nonwaiting reservation: nested around callbacks must never wait for a
    /// slot held by their own parent. Saturation refuses the next effect.
    pub(super) fn reserve_execution(
        self: &Arc<Self>,
        generation: Arc<()>,
        owner: Arc<()>,
        registration: ToolExecutionRegistration,
    ) -> Result<ExecutionPermit, ToolRuntimeError> {
        self.reserve_effect(
            generation,
            owner,
            EffectRegistration::Execution(registration),
        )
    }
    /// A public around/delegate callback reserves capacity by identity only.
    pub(super) fn reserve_callback(
        self: &Arc<Self>,
        generation: Arc<()>,
        owner: Arc<()>,
    ) -> Result<ExecutionPermit, ToolRuntimeError> {
        self.reserve_effect(
            generation,
            owner,
            EffectRegistration::Callback(Arc::new(())),
        )
    }
    pub(super) fn reserve_after(
        self: &Arc<Self>,
        generation: Arc<()>,
        owner: Arc<()>,
        registration: ToolAfterRegistration,
    ) -> Result<ExecutionPermit, ToolRuntimeError> {
        self.reserve_effect(generation, owner, EffectRegistration::After(registration))
    }
    fn reserve_effect(
        self: &Arc<Self>,
        generation: Arc<()>,
        owner: Arc<()>,
        registration: EffectRegistration,
    ) -> Result<ExecutionPermit, ToolRuntimeError> {
        let result = (|| {
            let mut state = self
                .state
                .lock()
                .map_err(|_| ToolRuntimeError::Unavailable)?;
            if state.closed
                || state.execution_tasks.len() >= self.limits.max_execution_tasks.get()
                || !state.active.values().any(|active| {
                    Arc::ptr_eq(&active.owner, &owner)
                        && !active.worker_completed
                        && Arc::ptr_eq(&active.generation, &generation)
                })
            {
                return Err(ToolRuntimeError::Unavailable);
            }
            let id = state
                .next
                .checked_add(1)
                .ok_or(ToolRuntimeError::Unavailable)?;
            state.next = id;
            state.execution_tasks.insert(
                id,
                ExecutionTask {
                    generation,
                    owner,
                    registration,
                },
            );
            Ok(ExecutionPermit {
                host: self.clone(),
                id,
            })
        })();
        self.record_resource(
            observability_service_contracts::RuntimeResourceKind::Effect,
            result
                .as_ref()
                .map_or_else(super::diagnostics::error_outcome, |_| {
                    observability_service_contracts::OperationOutcome::Success
                }),
        );
        result
    }
    pub(super) async fn drain_execution(
        &self,
        registration: &ToolExecutionRegistration,
    ) -> Result<(), ToolRuntimeError> {
        self.drain_effect(&EffectRegistration::Execution(registration.clone()))
            .await
    }
    pub(super) async fn drain_after(
        &self,
        registration: &ToolAfterRegistration,
    ) -> Result<(), ToolRuntimeError> {
        self.drain_effect(&EffectRegistration::After(registration.clone()))
            .await
    }
    async fn drain_effect(
        &self,
        registration: &EffectRegistration,
    ) -> Result<(), ToolRuntimeError> {
        let observation = self
            .diagnostics
            .root(observability_service_contracts::OperationKind::Drain);
        self.snapshot_into(&observation);
        let result = async {
            let wait = async {
                loop {
                    let changed = self.changed.notified();
                    tokio::pin!(changed);
                    changed.as_mut().enable();
                    let remaining = self
                        .state
                        .lock()
                        .map_err(|_| ToolRuntimeError::Unavailable)?
                        .execution_tasks
                        .values()
                        .any(|task| &task.registration == registration);
                    if !remaining {
                        return Ok(());
                    }
                    changed.await;
                }
            };
            tokio::time::timeout(self.limits.retirement_timeout, wait)
                .await
                .map_err(|_| ToolRuntimeError::Timeout)?
        }
        .await;
        self.snapshot_into(&observation);
        observation.result(result)
    }
    pub(super) fn cancel_generation(&self, generation: &Arc<()>) {
        if let Ok(state) = self.state.lock() {
            for active in state
                .active
                .values()
                .filter(|active| Arc::ptr_eq(&active.generation, generation))
            {
                active.signal.cancel();
            }
        }
    }
    pub(super) async fn drain_generation(
        &self,
        generation: &Arc<()>,
    ) -> Result<(), ToolRuntimeError> {
        let observation = self
            .diagnostics
            .root(observability_service_contracts::OperationKind::Drain);
        self.snapshot_into(&observation);
        let result = async {
            self.cancel_generation(generation);
            let wait = async {
                loop {
                    let changed = self.changed.notified();
                    tokio::pin!(changed);
                    changed.as_mut().enable();
                    let remaining = {
                        let state = self
                            .state
                            .lock()
                            .map_err(|_| ToolRuntimeError::Unavailable)?;
                        state
                            .active
                            .values()
                            .any(|active| Arc::ptr_eq(&active.generation, generation))
                            || state
                                .execution_tasks
                                .values()
                                .any(|task| Arc::ptr_eq(&task.generation, generation))
                            || state
                                .notifications
                                .values()
                                .any(|owner| Arc::ptr_eq(&owner.generation, generation))
                    };
                    if !remaining {
                        return Ok(());
                    }
                    changed.await;
                }
            };
            tokio::time::timeout(self.limits.retirement_timeout, wait)
                .await
                .map_err(|_| ToolRuntimeError::Timeout)?
        }
        .await;
        self.snapshot_into(&observation);
        observation.result(result)
    }
}

pub(super) struct NotificationPermit {
    host: Arc<HostInner>,
    id: u64,
}
impl NotificationPermit {
    /// An admitted prefix remains owned while testing/performing the transfer.
    /// On failure its actual future must be destroyed before dropping this
    /// permit. Closure cannot revoke responsibility for an already admitted
    /// prefix; cancellation will settle its readonly tail under the same owner.
    pub(super) fn retain_tail(&self) -> Result<(), RecordedNotificationRejection> {
        let result = (|| {
            let mut state = self
                .host
                .state
                .lock()
                .map_err(|_| RecordedNotificationRejection::Unavailable)?;
            if state
                .notifications
                .get(&self.id)
                .is_none_or(|owner| owner.phase != NotificationPhase::Prefix)
            {
                return Err(RecordedNotificationRejection::Unavailable);
            }
            if state
                .notifications
                .values()
                .filter(|owner| owner.phase == NotificationPhase::Tail)
                .count()
                >= self.host.limits.max_notification_tasks.get()
            {
                return Err(RecordedNotificationRejection::Capacity);
            }
            state
                .notifications
                .get_mut(&self.id)
                .expect("admitted notification prefix")
                .phase = NotificationPhase::Tail;
            Ok(())
        })();
        self.host.record_resource(
            observability_service_contracts::RuntimeResourceKind::Notification,
            if result.is_ok() {
                observability_service_contracts::OperationOutcome::Success
            } else {
                observability_service_contracts::OperationOutcome::Error(
                    observability_service_contracts::OperationErrorClass::Unavailable,
                )
            },
        );
        result
    }
}
impl Drop for NotificationPermit {
    fn drop(&mut self) {
        if let Ok(mut state) = self.host.state.lock() {
            state.notifications.remove(&self.id);
        }
        self.host.changed.notify_waiters();
        self.host.record_resource(
            observability_service_contracts::RuntimeResourceKind::Notification,
            observability_service_contracts::OperationOutcome::Success,
        );
    }
}

/// Intentionally not a releasing Drop guard: executor failure before the join
/// receipt must retain the slot rather than pretend callback destruction ran.
pub(super) struct ActivePermit {
    host: Arc<HostInner>,
    id: u64,
}
impl ActivePermit {
    pub(super) fn complete(self) {
        if let Ok(mut state) = self.host.state.lock() {
            let owner = state.active.get_mut(&self.id).map(|active| {
                active.worker_completed = true;
                active.owner.clone()
            });
            if let Some(owner) = owner
                && !state
                    .execution_tasks
                    .values()
                    .any(|task| Arc::ptr_eq(&task.owner, &owner))
            {
                state.active.remove(&self.id);
            }
        }
        self.host.changed.notify_waiters();
        self.host.record_resource(
            observability_service_contracts::RuntimeResourceKind::Call,
            observability_service_contracts::OperationOutcome::Success,
        );
    }
}

/// Like ActivePermit, this releases only on an actual worker join receipt.
pub(super) struct ExecutionPermit {
    host: Arc<HostInner>,
    id: u64,
}
impl ExecutionPermit {
    pub(super) fn complete(self) {
        let removed = if let Ok(mut state) = self.host.state.lock() {
            let removed = state.execution_tasks.remove(&self.id);
            if let Some(task) = &removed {
                let remaining = state
                    .execution_tasks
                    .values()
                    .any(|other| Arc::ptr_eq(&task.owner, &other.owner));
                if !remaining {
                    state.active.retain(|_, active| {
                        !active.worker_completed || !Arc::ptr_eq(&active.owner, &task.owner)
                    });
                }
            }
            removed
        } else {
            None
        };
        drop(removed);
        self.host.changed.notify_waiters();
        self.host.record_resource(
            observability_service_contracts::RuntimeResourceKind::Effect,
            observability_service_contracts::OperationOutcome::Success,
        );
    }
}

#[cfg(test)]
#[path = "../../tests/unit/runtime/owner.rs"]
mod tests;
