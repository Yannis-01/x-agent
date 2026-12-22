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
    ToolAfterRegistration, ToolAuthority, ToolAuthorityVerifier, ToolExecutionRegistration,
    ToolPolicyId, ToolRegistration, ToolRuntimeError,
};

/// Runtime mechanism parameters. Following the reference implementation, the
/// runtime imposes no capacity ceilings on registration, policy counts,
/// concurrent calls, input/schema size or notification ownership: those
/// concerns belong to the concrete tool and its provider. What remains is what
/// the mechanism needs to make progress and stay memory-safe.
#[derive(Clone, Debug)]
pub struct ToolRuntimeLimits {
    /// Recursive JSON validation depth bound. An unbounded recursive walk would
    /// overflow the stack on hostile input before serde_json's own limit applies.
    pub max_json_depth: NonZeroUsize,
    /// Cancellation polling interval for owned callbacks and notification tails.
    pub cancellation_poll: Duration,
    /// Per-channel progress coalescing interval.
    pub progress_interval: Duration,
    /// Optional deadline for after-governance producers. `None` (the default)
    /// waits indefinitely, matching the reference implementations; a deployment
    /// running untrusted after policies can set a bound.
    pub governance_timeout: Option<Duration>,
}
/// Production baseline. No product ceilings, matching the reference
/// implementations: tool arguments, schema size, registration counts and
/// governance deadlines are unbounded, and each tool owns its own limits.
impl Default for ToolRuntimeLimits {
    fn default() -> Self {
        let n = |v| NonZeroUsize::new(v).expect("nonzero limit");
        Self {
            max_json_depth: n(128),
            cancellation_poll: Duration::from_millis(50),
            progress_interval: Duration::from_millis(20),
            governance_timeout: None,
        }
    }
}
impl ToolRuntimeLimits {
    pub fn validate(&self) -> Result<(), ToolRuntimeError> {
        if self.max_json_depth.get() > 128
            || [self.cancellation_poll, self.progress_interval]
                .iter()
                .any(|duration| {
                    duration.is_zero() || Instant::now().checked_add(*duration).is_none()
                })
            || self.governance_timeout.is_some_and(|duration| {
                duration.is_zero() || Instant::now().checked_add(duration).is_none()
            })
        {
            return Err(ToolRuntimeError::InvalidDefinition {
                detail: "runtime limits require supported JSON depth (1..=128) and finite positive durations".into(),
            });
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
/// The physical owner supplies no caller identity, policy or diagnostic parent.
/// Capture the independently scoped trace here, before spawning a callback,
/// rather than on the new task's first poll.
pub(super) fn in_call_owner<F: Future>(
    host: Weak<HostInner>,
    owner: Arc<()>,
    future: F,
) -> impl Future<Output = F::Output> {
    agent_telemetry::Scope::current().during(agent_observation::inherit_context(
        CURRENT_OWNER.scope(CurrentOwner { host, owner }, future),
    ))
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
type DispatchAdmission = dyn Fn(&str, &str, &str, &str, &serde_json::Value) -> bool + Send + Sync;
pub(crate) struct HostInner {
    pub(super) dispatch_admission: Option<Arc<DispatchAdmission>>,
    pub(crate) diagnostics: super::diagnostics::Diagnostics,
    pub(crate) authority: ToolAuthorityVerifier,
    /// Mints the caller for deferred per-instance policies; it never authorizes by itself.
    pub(crate) authority_minter: Arc<ToolAuthority>,
    pub(crate) agent_policies: Arc<super::agent_policy::AgentPolicyRegistry>,
    pub(super) limits: ToolRuntimeLimits,
    pub(super) required_before: Vec<ToolPolicyId>,
    pub(super) required_after: Vec<ToolPolicyId>,
    pub(super) executor: Handle,
    state: Mutex<State>,
    changed: Notify,
}

/// Explicit process-local owner for Runtime work. Reuse this same host
/// across remounts: timed-out retiring callbacks retain their actual slots.
/// Dropping the host requests cooperative cancellation; it never claims that
/// dropping or aborting an arbitrary callback future proves external cleanup.
pub struct ToolRuntimeHost {
    pub(crate) inner: Arc<HostInner>,
}
impl ToolRuntimeHost {
    /// The host may bind a final admission check to the actual session, run, call ID,
    /// name and rewritten arguments. This runs after existing permission checks.
    pub fn with_dispatch_admission(
        mut self,
        admit: impl Fn(&str, &str, &str, &str, &serde_json::Value) -> bool + Send + Sync + 'static,
    ) -> Result<Self, ToolRuntimeError> {
        Arc::get_mut(&mut self.inner)
            .ok_or(ToolRuntimeError::Unavailable)?
            .dispatch_admission = Some(Arc::new(admit));
        Ok(self)
    }

    /// Configure mandatory policy identities before publishing this host. An
    /// active/shared host cannot be reconfigured underneath admitted calls.
    pub fn with_required_before(
        mut self,
        required: Vec<ToolPolicyId>,
    ) -> Result<Self, ToolRuntimeError> {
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
        Arc::get_mut(&mut self.inner)
            .ok_or(ToolRuntimeError::Unavailable)?
            .required_after = required;
        Ok(self)
    }
    /// Supply the formal writer retained by trusted process assembly. Recording
    /// refusal/closure affects diagnostics only, never callback authorization or
    /// results. The recording owner has its own explicit lifecycle.
    pub fn new(
        authority: Arc<ToolAuthority>,
        limits: ToolRuntimeLimits,
        executor: Handle,
        recorder: observability_service_contracts::OperationRecorder,
    ) -> Result<Self, ToolRuntimeError> {
        limits.validate()?;
        let verifier = authority.verifier();
        Ok(Self {
            inner: Arc::new(HostInner {
                diagnostics: super::diagnostics::Diagnostics::new(recorder),
                authority: verifier,
                authority_minter: Arc::clone(&authority),
                agent_policies: Arc::new(super::agent_policy::AgentPolicyRegistry::new()),
                limits,
                required_before: Vec::new(),
                dispatch_admission: None,
                required_after: Vec::new(),
                executor,
                state: Mutex::new(State::default()),
                changed: Notify::new(),
            }),
        })
    }
    /// The per-instance policy table populated from gent.loop_start.
    pub fn agent_policies(&self) -> &Arc<super::agent_policy::AgentPolicyRegistry> {
        &self.inner.agent_policies
    }
    pub fn active_calls(&self) -> usize {
        self.inner
            .state
            .lock()
            .map(|state| state.active.len())
            .unwrap_or(usize::MAX)
    }
    /// Actual prefixes and tails, including work whose retirement timed out.
    pub fn active_notifications(&self) -> usize {
        self.inner
            .state
            .lock()
            .map(|state| state.notifications.len())
            .unwrap_or(usize::MAX)
    }
    pub fn active_execution_tasks(&self) -> usize {
        self.inner
            .state
            .lock()
            .map(|state| state.execution_tasks.len())
            .unwrap_or(usize::MAX)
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
            if closed {
                return Err(RecordedNotificationRejection::Closed);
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
            if state.closed {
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
            wait.await
        }
        .await;
        self.snapshot_into(&observation);
        observation.result(result)
    }
    /// A public around/delegate callback is admitted by identity only.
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
            wait.await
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
            wait.await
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
