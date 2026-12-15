//! Execution ownership of the ToolPort adapter (adapters_and_migration.md 3.5/4.2).
//!
//! The registry holds the live prepared token between prepare_and_gate and
//! commit_and_execute, and the background execution workers afterwards. It
//! propagates cancellation and joins real work on retirement; it never owns
//! business history. A caller that stops waiting does not make the work
//! disappear: the worker keeps its receipt durable for query_receipt.
//!
//! Known limitation of the minimal adapter: the existing ToolGateway couples
//! prepare and invoke through a process-local dispatch oneshot, so the prepared
//! token (and its waiting work future) stays resident here until commit or
//! retirement. Cross-restart recovery never re-prepares; it uses query_receipt.

use std::collections::BTreeMap;
use std::sync::Mutex;

use core_contracts::CancellationToken;
use core_contracts::agent_kernel::{CallId, KernelError, KernelErrorCode, PermitId, RunId};
use tokio::task::JoinHandle;
use tool_execution_contracts::ToolPreparedCall;

use super::verdict::PermissionVerdict;

/// A prepared token resident between prepare and commit.
pub struct PreparedEntry {
    /// The frozen, dispatchable prepared call.
    pub prepared: ToolPreparedCall,
    /// The execution signal; cancelling it stops the waiting work future.
    pub cancel: CancellationToken,
    /// 放行之前得出的权限检查结论；内核在裁决时读取。
    pub verdict: PermissionVerdict,
}

/// A background execution worker.
pub struct WorkerEntry {
    /// Join handle proving actual work completion.
    pub join: JoinHandle<()>,
    /// Cancellation propagated into the tool body.
    pub cancel: CancellationToken,
}

#[derive(Default)]
struct OwnerState {
    prepared: BTreeMap<(RunId, CallId), PreparedEntry>,
    workers: BTreeMap<PermitId, WorkerEntry>,
    closed: bool,
}

/// Registry of resident prepared tokens and in-flight execution workers.
#[derive(Default)]
pub struct ExecutionOwnerRegistry {
    state: Mutex<OwnerState>,
}

impl ExecutionOwnerRegistry {
    /// Creates an empty, open registry.
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, OwnerState>, KernelError> {
        self.state.lock().map_err(|_| {
            KernelError::new(
                KernelErrorCode::Internal,
                "execution owner lock is poisoned",
            )
        })
    }

    /// Whether the registry is closed to new work.
    pub fn is_closed(&self) -> bool {
        self.lock().map(|state| state.closed).unwrap_or(true)
    }

    /// Residents a prepared token for one call.
    pub fn insert_prepared(
        &self,
        run_id: RunId,
        call_id: CallId,
        entry: PreparedEntry,
    ) -> Result<(), KernelError> {
        let mut state = self.lock()?;
        if state.closed {
            return Err(not_ready());
        }
        if let Some(previous) = state.prepared.insert((run_id, call_id), entry) {
            previous.cancel.cancel();
        }
        Ok(())
    }

    /// 读取一次调用在放行之前得出的权限检查结论；不取走准备结果。
    ///
    /// 调用尚未准备、或已经取走准备结果时返回 `None`。
    pub fn verdict_of(
        &self,
        run_id: &RunId,
        call_id: &CallId,
    ) -> Result<Option<PermissionVerdict>, KernelError> {
        let state = self.lock()?;
        Ok(state
            .prepared
            .get(&(run_id.clone(), call_id.clone()))
            .map(|entry| entry.verdict.clone()))
    }

    /// Trusted presentation from the resident runtime preparation.
    pub fn presentation_of(
        &self,
        run_id: &RunId,
        call_id: &CallId,
    ) -> Result<Option<(Option<String>, String)>, KernelError> {
        Ok(self
            .lock()?
            .prepared
            .get(&(run_id.clone(), call_id.clone()))
            .map(|entry| {
                let data = entry.prepared.data();
                (
                    data.context()
                        .request()
                        .session_id
                        .as_ref()
                        .map(|id| id.as_str().to_owned()),
                    data.call().name.as_str().to_owned(),
                )
            }))
    }

    /// Takes the resident prepared token of one call, if present.
    pub fn take_prepared(
        &self,
        run_id: &RunId,
        call_id: &CallId,
    ) -> Result<Option<PreparedEntry>, KernelError> {
        let mut state = self.lock()?;
        Ok(state.prepared.remove(&(run_id.clone(), call_id.clone())))
    }

    /// Registers a background execution worker.
    pub fn insert_worker(
        &self,
        permit_id: PermitId,
        entry: WorkerEntry,
    ) -> Result<(), KernelError> {
        let mut state = self.lock()?;
        if state.closed {
            entry.cancel.cancel();
            return Err(not_ready());
        }
        state.workers.insert(permit_id, entry);
        Ok(())
    }

    /// Removes a finished worker without joining it.
    pub fn remove_worker(&self, permit_id: &PermitId) -> Result<(), KernelError> {
        let mut state = self.lock()?;
        state.workers.remove(permit_id);
        Ok(())
    }

    /// Closes the registry, cancels resident work and joins drained workers.
    pub async fn drain(&self) {
        if let Ok(joins) = self.close() {
            for join in joins {
                let _ = join.await;
            }
        }
    }

    /// Closes the registry to new work and cancels every resident token and
    /// worker. Callers then join the drained workers.
    pub fn close(&self) -> Result<Vec<JoinHandle<()>>, KernelError> {
        let mut state = self.lock()?;
        state.closed = true;
        for entry in state.prepared.values() {
            entry.cancel.cancel();
        }
        state.prepared.clear();
        let mut joins = Vec::new();
        for entry in state.workers.values_mut() {
            entry.cancel.cancel();
        }
        for entry in std::mem::take(&mut state.workers).into_values() {
            joins.push(entry.join);
        }
        Ok(joins)
    }
}

fn not_ready() -> KernelError {
    KernelError::new(
        KernelErrorCode::NotReady,
        "tool port generation is closed to new executions",
    )
}
