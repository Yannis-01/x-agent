//! The in-memory reference RunStore: Turn-serialized write transactions and
//! consistent snapshot reads behind one mutex.

pub use agent_core_kernel::digest;

mod read;
pub mod sqlite;
mod state;
mod write;

use std::sync::{Arc, Mutex, MutexGuard};

use agent_core_spec::agent_kernel::{
    AdmitRun, ExecutionGrantMirrorWriter, GrantMirrorReceipt, GrantMirrorWrite, HistoryPage,
    HistoryQuery, LoadRun, PublishBatch, PublishScan, RecoveryBatch, RecoveryScan, ResumeRun,
    RunLease, RunSnapshot, RunStore,
};
use agent_core_spec::agent_kernel::{
    BarrierReceipt, BarrierRequest, CommitFacts, CommitReceipt, ExecutionPermit, KernelError,
    KernelErrorCode, OpenExecutionGate,
};
use futures_util::future::BoxFuture;

use state::StoreState;

/// In-memory reference implementation of the AgentKernel RunStore port.
///
/// Semantics follow storage_and_policy.md chapter 3/5 and
/// commit_and_recovery.md 3.2/3.4/3.7: one serializable write domain per Turn,
/// monotonic fences, operation-id idempotency, one revision step per atomic
/// batch, one contiguous commit_seq per appended fact, a single permit per
/// grant and a consistent-read pre-send barrier.
///
/// The reference form serializes all Turns behind one mutex (stricter than
/// the required per-Turn serialization) and applies each write transaction to
/// a cloned draft that is swapped in only on complete success. It provides no
/// cross-process durability; a durable engine must replace the draft/swap
/// mechanism with real transactions while keeping the same predicates.
pub struct MemoryRunStore {
    state: Mutex<StoreState>,
}

impl MemoryRunStore {
    /// Creates an empty store with no Turns.
    pub fn new() -> Self {
        Self {
            state: Mutex::new(StoreState::default()),
        }
    }

    fn lock(&self) -> Result<MutexGuard<'_, StoreState>, KernelError> {
        self.state
            .lock()
            .map_err(|_| KernelError::new(KernelErrorCode::Internal, "run store lock is poisoned"))
    }
}

impl Default for MemoryRunStore {
    fn default() -> Self {
        Self::new()
    }
}

impl RunStore for MemoryRunStore {
    fn admit<'a>(&'a self, request: AdmitRun) -> BoxFuture<'a, Result<RunLease, KernelError>> {
        Box::pin(async move {
            let mut guard = self.lock()?;
            write::admit(&mut guard, request)
        })
    }

    fn resume<'a>(&'a self, request: ResumeRun) -> BoxFuture<'a, Result<RunLease, KernelError>> {
        Box::pin(async move {
            let mut guard = self.lock()?;
            write::resume(&mut guard, request)
        })
    }

    fn load<'a>(&'a self, request: LoadRun) -> BoxFuture<'a, Result<RunSnapshot, KernelError>> {
        Box::pin(async move {
            let guard = self.lock()?;
            read::load(&guard, request)
        })
    }

    fn history<'a>(
        &'a self,
        query: HistoryQuery,
    ) -> BoxFuture<'a, Result<HistoryPage, KernelError>> {
        Box::pin(async move {
            let guard = self.lock()?;
            read::history(&guard, query)
        })
    }

    fn commit<'a>(
        &'a self,
        request: CommitFacts,
    ) -> BoxFuture<'a, Result<CommitReceipt, KernelError>> {
        Box::pin(async move {
            let mut guard = self.lock()?;
            write::commit(&mut guard, request)
        })
    }

    fn open_execution_gate<'a>(
        &'a self,
        request: OpenExecutionGate,
    ) -> BoxFuture<'a, Result<ExecutionPermit, KernelError>> {
        Box::pin(async move {
            let mut guard = self.lock()?;
            write::open_gate(&mut guard, request)
        })
    }

    fn assert_pre_send_barrier<'a>(
        &'a self,
        request: BarrierRequest,
    ) -> BoxFuture<'a, Result<BarrierReceipt, KernelError>> {
        Box::pin(async move {
            let guard = self.lock()?;
            read::barrier(&guard, request)
        })
    }

    fn scan_recovery<'a>(
        &'a self,
        request: RecoveryScan,
    ) -> BoxFuture<'a, Result<RecoveryBatch, KernelError>> {
        Box::pin(async move {
            let guard = self.lock()?;
            read::recovery_scan(&guard, request)
        })
    }

    fn scan_publishable<'a>(
        &'a self,
        request: PublishScan,
    ) -> BoxFuture<'a, Result<PublishBatch, KernelError>> {
        Box::pin(async move {
            let guard = self.lock()?;
            read::publish_scan(&guard, request)
        })
    }
}

impl ExecutionGrantMirrorWriter for MemoryRunStore {
    fn apply<'a>(
        &'a self,
        request: GrantMirrorWrite,
    ) -> BoxFuture<'a, Result<GrantMirrorReceipt, KernelError>> {
        Box::pin(async move {
            let mut guard = self.lock()?;
            write::apply_mirror(&mut guard, request)
        })
    }
}

/// 共享所有权包装：把同一 `Arc<MemoryRunStore>` 接入 RunStore 服务槽，
/// 同时保留具体句柄供授权镜像 writer 与测试断言使用。
pub struct SharedRunStore(pub Arc<MemoryRunStore>);

impl RunStore for SharedRunStore {
    fn admit<'a>(&'a self, request: AdmitRun) -> BoxFuture<'a, Result<RunLease, KernelError>> {
        self.0.admit(request)
    }
    fn resume<'a>(&'a self, request: ResumeRun) -> BoxFuture<'a, Result<RunLease, KernelError>> {
        self.0.resume(request)
    }
    fn load<'a>(&'a self, request: LoadRun) -> BoxFuture<'a, Result<RunSnapshot, KernelError>> {
        self.0.load(request)
    }
    fn history<'a>(
        &'a self,
        query: HistoryQuery,
    ) -> BoxFuture<'a, Result<HistoryPage, KernelError>> {
        self.0.history(query)
    }
    fn commit<'a>(
        &'a self,
        request: CommitFacts,
    ) -> BoxFuture<'a, Result<CommitReceipt, KernelError>> {
        self.0.commit(request)
    }
    fn open_execution_gate<'a>(
        &'a self,
        request: OpenExecutionGate,
    ) -> BoxFuture<'a, Result<ExecutionPermit, KernelError>> {
        self.0.open_execution_gate(request)
    }
    fn assert_pre_send_barrier<'a>(
        &'a self,
        request: BarrierRequest,
    ) -> BoxFuture<'a, Result<BarrierReceipt, KernelError>> {
        self.0.assert_pre_send_barrier(request)
    }
    fn scan_recovery<'a>(
        &'a self,
        request: RecoveryScan,
    ) -> BoxFuture<'a, Result<RecoveryBatch, KernelError>> {
        self.0.scan_recovery(request)
    }
    fn scan_publishable<'a>(
        &'a self,
        request: PublishScan,
    ) -> BoxFuture<'a, Result<PublishBatch, KernelError>> {
        self.0.scan_publishable(request)
    }
}
