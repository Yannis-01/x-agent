//! Explicit bounded owner, independent of any Cordis generation.
use super::{LocalSubprocessExecutor, ProcessState, ReleaseState, ScopeGate};
use core_contracts::CancellationToken;
use std::{
    collections::BTreeMap,
    num::NonZeroUsize,
    sync::{Arc, Mutex, atomic::Ordering},
    time::Duration,
};
use subprocess_contracts::SubprocessError;
use tokio::{sync::Notify, task::JoinHandle};

/// Host policy. Every value is supplied explicitly by the application.
pub struct LocalSubprocessHostConfig {
    pub capacity: NonZeroUsize,
    /// Bounds generation retirement observation, without shortening Spec grace.
    pub retirement_observation_timeout: Duration,
    /// Bounds confirmation after force/observation failure, not graceful waiting.
    pub post_kill_confirmation_timeout: Duration,
}
/// Unique application owner. Views do not keep this owner alive.
///
/// Dropping the owner closes admission, requests force cleanup and cancels local
/// IO without waiting on a supervisor. That best-effort boundary is reported as
/// unconfirmed; it never manufactures a resource-release receipt.
pub struct LocalSubprocessHost {
    pub(super) inner: Arc<HostInner>,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LocalSubprocessHostPhase {
    Open,
    Closing,
    Closed,
    OwnerDropped,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LocalSubprocessRangePhase {
    Reserved,
    Owned,
    /// The call settled, but its native owner and capacity slot remain retained.
    Unconfirmed,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LocalSubprocessRangeSnapshot {
    /// Host-local admission identity, not a reusable operating-system PID.
    pub range_id: u64,
    pub phase: LocalSubprocessRangePhase,
    pub failure: Option<String>,
}
#[derive(Clone, Debug)]
pub struct LocalSubprocessHostSnapshot {
    pub phase: LocalSubprocessHostPhase,
    pub capacity: NonZeroUsize,
    pub occupied: usize,
    pub ranges: Vec<LocalSubprocessRangeSnapshot>,
    /// Slots returned by a resource proof or proof that no child was created.
    pub released_total: u64,
    pub cleanup_failure_count: u64,
    pub first_cleanup_failure: Option<String>,
}
#[derive(Clone, Debug)]
pub struct LocalSubprocessShutdownReport {
    pub snapshot: LocalSubprocessHostSnapshot,
    pub all_released: bool,
}
#[derive(Clone, Debug)]
pub enum LocalSubprocessShutdownError {
    InvalidTimeout,
    Failed(LocalSubprocessShutdownReport),
}
impl std::fmt::Display for LocalSubprocessShutdownError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidTimeout => f.write_str("invalid subprocess shutdown timeout"),
            Self::Failed(report) => write!(
                f,
                "subprocess cleanup incomplete: {} occupied; {} failures",
                report.snapshot.occupied, report.snapshot.cleanup_failure_count
            ),
        }
    }
}
impl std::error::Error for LocalSubprocessShutdownError {}
/// Metadata only; retaining this observer never retains an OS range or slot.
#[derive(Clone)]
pub struct LocalSubprocessHostObserver {
    metadata: Arc<Mutex<LocalSubprocessHostSnapshot>>,
}
impl LocalSubprocessHostObserver {
    pub fn snapshot(&self) -> LocalSubprocessHostSnapshot {
        self.metadata
            .lock()
            .expect("host observation poisoned")
            .clone()
    }
}

struct Record {
    state: Arc<ProcessState>,
    worker: Option<JoinHandle<()>>,
}
struct Gate {
    phase: LocalSubprocessHostPhase,
    next: u64,
    entries: BTreeMap<u64, Record>,
    released: u64,
    failures: u64,
    first_failure: Option<String>,
}
pub(super) struct HostInner {
    gate: Mutex<Gate>,
    pub(super) config: LocalSubprocessHostConfig,
    changed: Notify,
    metadata: Arc<Mutex<LocalSubprocessHostSnapshot>>,
    #[cfg(test)]
    pub(super) next_release_barrier: Mutex<Option<Arc<tests::ReleaseBarrier>>>,
    #[cfg(test)]
    pub(super) next_creation_barrier: Mutex<Option<Arc<tests::CreationBarrier>>>,
    #[cfg(test)]
    pub(super) next_registration_barrier: Mutex<Option<Arc<tests::CreationBarrier>>>,
    #[cfg(test)]
    pub(super) next_external_writer: Mutex<Option<Arc<tests::ExternalWriter>>>,
    #[cfg(test)]
    pub(super) next_io_drop_barrier: Mutex<Option<Arc<tests::IoDropBarrier>>>,
}
impl LocalSubprocessHost {
    /// Creates one admission pool; all views and plugin remounts share it.
    pub fn new(config: LocalSubprocessHostConfig) -> Result<Self, SubprocessError> {
        if config.post_kill_confirmation_timeout.is_zero()
            || !finite(config.post_kill_confirmation_timeout)
            || !finite(config.retirement_observation_timeout)
        {
            return Err(SubprocessError::InvalidSpec { detail:"host cleanup budgets must be representable; post-kill confirmation must be positive".into() });
        }
        let snapshot = LocalSubprocessHostSnapshot {
            phase: LocalSubprocessHostPhase::Open,
            capacity: config.capacity,
            occupied: 0,
            ranges: Vec::new(),
            released_total: 0,
            cleanup_failure_count: 0,
            first_cleanup_failure: None,
        };
        Ok(Self {
            inner: Arc::new(HostInner {
                gate: Mutex::new(Gate {
                    phase: LocalSubprocessHostPhase::Open,
                    next: 1,
                    entries: BTreeMap::new(),
                    released: 0,
                    failures: 0,
                    first_failure: None,
                }),
                config,
                changed: Notify::new(),
                metadata: Arc::new(Mutex::new(snapshot)),
                #[cfg(test)]
                next_release_barrier: Mutex::new(None),
                #[cfg(test)]
                next_creation_barrier: Mutex::new(None),
                #[cfg(test)]
                next_registration_barrier: Mutex::new(None),
                #[cfg(test)]
                next_external_writer: Mutex::new(None),
                #[cfg(test)]
                next_io_drop_barrier: Mutex::new(None),
            }),
        })
    }
    /// Returns a weak view that becomes unavailable when this owner is dropped.
    pub fn executor(&self) -> LocalSubprocessExecutor {
        LocalSubprocessExecutor {
            host: Arc::downgrade(&self.inner),
        }
    }
    pub fn observer(&self) -> LocalSubprocessHostObserver {
        LocalSubprocessHostObserver {
            metadata: self.inner.metadata.clone(),
        }
    }
    pub fn snapshot(&self) -> LocalSubprocessHostSnapshot {
        self.inner.snapshot()
    }
    /// Permanently closes admission and requests each range's normal termination.
    ///
    /// The observation timeout does not shorten a request's termination grace.
    /// A failed report preserves all unconfirmed native owners and slots. A
    /// historical cleanup error remains an error even if `all_released` is true.
    /// Retained identities are rechecked within each later observation budget;
    /// obtaining a release proof does not rewrite an earlier operation error.
    pub async fn shutdown(
        &self,
        timeout: Duration,
    ) -> Result<LocalSubprocessShutdownReport, LocalSubprocessShutdownError> {
        if !finite(timeout) {
            return Err(LocalSubprocessShutdownError::InvalidTimeout);
        }
        let states = {
            let mut gate = self.inner.gate.lock().expect("host gate poisoned");
            if gate.phase == LocalSubprocessHostPhase::Open {
                gate.phase = if gate.entries.is_empty() {
                    LocalSubprocessHostPhase::Closed
                } else {
                    LocalSubprocessHostPhase::Closing
                };
            }
            gate.entries
                .values()
                .map(|entry| entry.state.clone())
                .collect::<Vec<_>>()
        };
        for state in states {
            state.request_termination();
        }
        let started = tokio::time::Instant::now();
        loop {
            let changed = self.inner.changed.notified();
            self.inner.recheck_unconfirmed(None);
            let snapshot = self.snapshot();
            let all_released = snapshot.occupied == 0;
            let report = LocalSubprocessShutdownReport {
                snapshot,
                all_released,
            };
            if all_released {
                return if report.snapshot.cleanup_failure_count == 0 {
                    Ok(report)
                } else {
                    Err(LocalSubprocessShutdownError::Failed(report))
                };
            }
            if started.elapsed() >= timeout {
                return Err(LocalSubprocessShutdownError::Failed(report));
            }
            tokio::select! { _=changed=>{}, _=tokio::time::sleep(timeout.saturating_sub(started.elapsed()))=>{} }
        }
    }
}
impl Drop for LocalSubprocessHost {
    fn drop(&mut self) {
        let records = {
            let mut gate = self.inner.gate.lock().expect("host gate poisoned");
            gate.phase = LocalSubprocessHostPhase::OwnerDropped;
            self.inner.publish(&gate);
            {
                let mut metadata = self
                    .inner
                    .metadata
                    .lock()
                    .expect("host observation poisoned");
                let mut newly_unconfirmed = 0u64;
                for range in &mut metadata.ranges {
                    if range.phase != LocalSubprocessRangePhase::Unconfirmed {
                        newly_unconfirmed = newly_unconfirmed.saturating_add(1);
                    }
                    range.phase = LocalSubprocessRangePhase::Unconfirmed;
                    range.failure.get_or_insert_with(|| {
                        "explicit host owner dropped before release proof".into()
                    });
                }
                metadata.cleanup_failure_count = metadata
                    .cleanup_failure_count
                    .saturating_add(newly_unconfirmed);
                if newly_unconfirmed != 0 && metadata.first_cleanup_failure.is_none() {
                    metadata.first_cleanup_failure =
                        Some("explicit host owner dropped before release proof".into());
                }
            }
            std::mem::take(&mut gate.entries)
        };
        for (_, record) in records {
            record.state.owner_dropped();
            if let Some(worker) = record.worker {
                worker.abort();
            }
        }
    }
}

impl HostInner {
    fn recheck_unconfirmed(&self, scope: Option<&ScopeGate>) {
        let states = {
            let gate = self.gate.lock().expect("host gate poisoned");
            gate.entries
                .values()
                .filter(|record| {
                    scope.is_none_or(|scope| {
                        record
                            .state
                            .scope
                            .as_ref()
                            .is_some_and(|owner| std::ptr::eq(owner.as_ref(), scope))
                    })
                })
                .map(|record| record.state.clone())
                .collect::<Vec<_>>()
        };
        for state in states {
            state.recheck_unconfirmed();
        }
    }
    pub(super) fn owner_has_dropped(&self) -> bool {
        self.gate.lock().expect("host gate poisoned").phase
            == LocalSubprocessHostPhase::OwnerDropped
    }
    pub(super) fn check_open(&self) -> Result<(), SubprocessError> {
        if self.gate.lock().expect("host gate poisoned").phase == LocalSubprocessHostPhase::Open {
            Ok(())
        } else {
            Err(SubprocessError::Unavailable)
        }
    }
    pub(super) fn reserve(
        self: &Arc<Self>,
        grace: Duration,
        cancellation: CancellationToken,
        scope: Option<Arc<ScopeGate>>,
    ) -> Result<Arc<ProcessState>, SubprocessError> {
        let mut gate = self.gate.lock().expect("host gate poisoned");
        if gate.phase != LocalSubprocessHostPhase::Open
            || gate.entries.len() >= self.config.capacity.get()
            || scope
                .as_ref()
                .is_some_and(|scope| scope.closed.load(Ordering::Acquire))
        {
            return Err(SubprocessError::Unavailable);
        }
        let id = gate.next;
        gate.next = gate
            .next
            .checked_add(1)
            .ok_or(SubprocessError::Unavailable)?;
        let state = Arc::new(ProcessState::new(
            id,
            Arc::downgrade(self),
            grace,
            cancellation,
            scope.clone(),
        ));
        if let Some(scope) = scope {
            scope.ids.lock().expect("scope IDs poisoned").insert(id);
        }
        gate.entries.insert(
            id,
            Record {
                state: state.clone(),
                worker: None,
            },
        );
        self.publish(&gate);
        Ok(state)
    }
    pub(super) fn register_worker(&self, id: u64, worker: JoinHandle<()>) {
        let mut gate = self.gate.lock().expect("host gate poisoned");
        if let Some(record) = gate.entries.get_mut(&id) {
            record.worker = Some(worker);
        } else {
            worker.abort();
        }
    }
    pub(super) fn released(&self, state: &ProcessState) {
        let removed = {
            let mut gate = self.gate.lock().expect("host gate poisoned");
            if let Some(scope) = &state.scope {
                scope
                    .ids
                    .lock()
                    .expect("scope IDs poisoned")
                    .remove(&state.id);
            }
            let removed = gate.entries.remove(&state.id);
            if removed.is_some() {
                gate.released = gate.released.saturating_add(1);
            }
            if gate.entries.is_empty() && gate.phase == LocalSubprocessHostPhase::Closing {
                gate.phase = LocalSubprocessHostPhase::Closed;
            }
            self.publish(&gate);
            removed
        };
        drop(removed);
        self.changed.notify_waiters();
    }
    pub(super) fn failure(&self, detail: &str) {
        let mut gate = self.gate.lock().expect("host gate poisoned");
        gate.failures = gate.failures.saturating_add(1);
        if gate.first_failure.is_none() {
            gate.first_failure = Some(detail.to_owned());
        }
        self.publish(&gate);
        self.changed.notify_waiters();
    }
    pub(super) fn changed(&self) {
        let gate = self.gate.lock().expect("host gate poisoned");
        self.publish(&gate);
        drop(gate);
        self.changed.notify_waiters();
    }
    fn publish(&self, gate: &Gate) {
        // Final owner-Drop diagnostics are a retained observation, not a table
        // emptied by destructor bookkeeping and subsequently reported released.
        if gate.phase == LocalSubprocessHostPhase::OwnerDropped
            && self
                .metadata
                .lock()
                .expect("host observation poisoned")
                .phase
                == LocalSubprocessHostPhase::OwnerDropped
        {
            return;
        }
        let ranges = gate
            .entries
            .values()
            .map(|entry| {
                let receipt = entry.state.release.lock().expect("range receipt poisoned");
                let (phase, failure) = match &*receipt {
                    ReleaseState::Reserved => (LocalSubprocessRangePhase::Reserved, None),
                    ReleaseState::Owned | ReleaseState::Released => {
                        (LocalSubprocessRangePhase::Owned, None)
                    }
                    ReleaseState::Unconfirmed(detail) => {
                        (LocalSubprocessRangePhase::Unconfirmed, Some(detail.clone()))
                    }
                };
                LocalSubprocessRangeSnapshot {
                    range_id: entry.state.id,
                    phase,
                    failure,
                }
            })
            .collect();
        *self.metadata.lock().expect("host observation poisoned") = LocalSubprocessHostSnapshot {
            phase: gate.phase.clone(),
            capacity: self.config.capacity,
            occupied: gate.entries.len(),
            ranges,
            released_total: gate.released,
            cleanup_failure_count: gate.failures,
            first_cleanup_failure: gate.first_failure.clone(),
        };
    }
    fn snapshot(&self) -> LocalSubprocessHostSnapshot {
        let gate = self.gate.lock().expect("host gate poisoned");
        self.publish(&gate);
        self.metadata
            .lock()
            .expect("host observation poisoned")
            .clone()
    }
    pub(crate) async fn retire_scope(&self, scope: &ScopeGate) -> std::io::Result<()> {
        scope.close();
        let states = {
            let gate = self.gate.lock().expect("host gate poisoned");
            gate.entries
                .values()
                .filter(|record| {
                    record
                        .state
                        .scope
                        .as_ref()
                        .is_some_and(|owner| std::ptr::eq(owner.as_ref(), scope))
                })
                .map(|record| record.state.clone())
                .collect::<Vec<_>>()
        };
        for state in states {
            state.request_termination();
        }
        let started = tokio::time::Instant::now();
        loop {
            let changed = self.changed.notified();
            self.recheck_unconfirmed(Some(scope));
            let ids = scope.ids.lock().expect("scope IDs poisoned").clone();
            if ids.is_empty() && scope.resolving.load(Ordering::Acquire) == 0 {
                let failures = scope.failures.lock().expect("scope failures poisoned");
                return if failures.0 == 0 {
                    Ok(())
                } else {
                    Err(std::io::Error::other(format!(
                        "{} range cleanup failures: {}",
                        failures.0,
                        failures.1.as_deref().unwrap_or("unknown")
                    )))
                };
            }
            if started.elapsed() >= self.config.retirement_observation_timeout {
                return Err(std::io::Error::other(format!(
                    "subprocess cleanup unconfirmed: {} retained ranges",
                    ids.len()
                )));
            }
            tokio::select! { _=changed=>{}, _=tokio::time::sleep(Duration::from_millis(10))=>{} }
        }
    }
}
pub(super) fn finite(timeout: Duration) -> bool {
    std::time::Instant::now().checked_add(timeout).is_some()
}

pub(super) struct Reservation {
    pub(super) state: Arc<ProcessState>,
    pub(super) committed: bool,
}
impl Drop for Reservation {
    fn drop(&mut self) {
        if !self.committed {
            self.state.no_process_created();
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/executor/host.rs"]
pub(super) mod tests;
