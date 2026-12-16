//! The durable SQLite RunStore: cross-process Turn write domains behind the
//! same predicates as the in-memory reference implementation.
//!
//! Every write transaction opens BEGIN IMMEDIATE, loads the Turn write domain
//! and the store counters into the shared internal state view, runs the exact
//! internal write predicate of the operation, writes the validated draft back
//! (append-only facts, upserted projections, conditional TurnHead advance) and
//! commits. Any failure drops the transaction, so no half batch is ever
//! visible. Reads run inside one deferred transaction and observe a single
//! consistent snapshot through the shared read predicates.
//!
//! Cross-process arbitration relies on SQLite's durable write lock plus the
//! TurnHead conditional write: a later process re-reads the committed fence,
//! revision and commit_seq high water marks, so old fences stay StaleRun and
//! stale expected_revision stays RevisionConflict across reopens.

mod codec;
mod load;
mod persist;
mod schema;

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use agent_core_spec::TurnId;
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
use rusqlite::{Connection, Transaction, TransactionBehavior};

use super::state::{self, StoreState};
use super::{read, write};
use persist::Baseline;

/// Durable SQLite implementation of the AgentKernel RunStore port.
///
/// Semantics are identical to [`super::MemoryRunStore`]: the write predicates
/// and read predicates are the very same functions, applied to state views
/// loaded inside a transaction. Each instance owns one connection; multiple
/// instances (in one process or across processes) may open the same database
/// file and are serialized by SQLite's BEGIN IMMEDIATE write lock, the
/// conditional TurnHead write and the durable unique constraints.
pub struct SqliteRunStore {
    connection: Mutex<Connection>,
}

impl SqliteRunStore {
    /// Opens (or creates) the durable store at `path` and applies migrations.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, KernelError> {
        let mut connection = Connection::open(path).map_err(map_sqlite)?;
        configure(&mut connection, true)?;
        schema::initialize(&mut connection)?;
        Ok(Self {
            connection: Mutex::new(connection),
        })
    }

    /// Opens a private in-memory store; useful for tests without durability.
    pub fn open_in_memory() -> Result<Self, KernelError> {
        let mut connection = Connection::open_in_memory().map_err(map_sqlite)?;
        configure(&mut connection, false)?;
        schema::initialize(&mut connection)?;
        Ok(Self {
            connection: Mutex::new(connection),
        })
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>, KernelError> {
        self.connection.lock().map_err(|_| {
            state::error(
                KernelErrorCode::Internal,
                "run store connection lock is poisoned",
            )
        })
    }

    /// One serializable Turn write transaction: load, predicate, write back.
    fn write_turn<T>(
        &self,
        turn_id: &TurnId,
        apply: impl FnOnce(&mut StoreState) -> Result<T, KernelError>,
        after: impl FnOnce(&Transaction<'_>, &T) -> Result<(), KernelError>,
    ) -> Result<T, KernelError> {
        let mut guard = self.lock()?;
        let transaction = guard
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(map_sqlite)?;
        let counters = load::load_counters(&transaction)?;
        let loaded = load::load_turn(&transaction, turn_id)?;
        let baseline = Baseline::of(loaded.as_ref());
        let mut state = StoreState {
            turns: std::collections::HashMap::new(),
            next_permit: counters.next_permit,
            next_system_fact: counters.next_system_fact,
        };
        if let Some(turn) = loaded {
            state.turns.insert(turn_id.clone(), turn);
        }
        // A predicate failure drops the transaction: nothing is persisted.
        let value = apply(&mut state)?;
        let turn = state.turns.get(turn_id).ok_or_else(|| {
            state::error(KernelErrorCode::Internal, "write transaction lost its Turn")
        })?;
        persist::persist_turn(&transaction, turn_id, turn, &baseline)?;
        persist::persist_counters(&transaction, state.next_permit, state.next_system_fact)?;
        after(&transaction, &value)?;
        transaction.commit().map_err(map_commit)?;
        Ok(value)
    }

    /// One consistent-snapshot read of a single Turn write domain.
    fn read_turn<T>(
        &self,
        turn_id: &TurnId,
        read: impl FnOnce(&StoreState) -> Result<T, KernelError>,
    ) -> Result<T, KernelError> {
        let mut guard = self.lock()?;
        let transaction = guard
            .transaction_with_behavior(TransactionBehavior::Deferred)
            .map_err(map_sqlite)?;
        let mut state = StoreState::default();
        if let Some(turn) = load::load_turn(&transaction, turn_id)? {
            state.turns.insert(turn_id.clone(), turn);
        }
        read(&state)
    }
}

/// Connection pragmas: bounded lock waits, FULL synchronous commits and WAL
/// so readers never observe uncommitted data nor block the write domain.
fn configure(connection: &mut Connection, wal: bool) -> Result<(), KernelError> {
    connection
        .busy_timeout(Duration::from_secs(5))
        .map_err(map_sqlite)?;
    if wal {
        let mode: String = connection
            .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
            .map_err(map_sqlite)?;
        if mode != "wal" {
            return Err(state::error(
                KernelErrorCode::Unavailable,
                "run store requires write-ahead logging",
            ));
        }
    }
    connection
        .pragma_update(None, "synchronous", "FULL")
        .map_err(map_sqlite)?;
    connection
        .pragma_update(None, "foreign_keys", "ON")
        .map_err(map_sqlite)?;
    Ok(())
}

/// Maps an engine failure before commit to a known-uncommitted category.
pub(super) fn map_sqlite(cause: rusqlite::Error) -> KernelError {
    match &cause {
        rusqlite::Error::SqliteFailure(failure, _) => match failure.code {
            rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked => {
                state::error(
                    KernelErrorCode::Unavailable,
                    "run store write domain is busy",
                )
            }
            rusqlite::ErrorCode::DiskFull => state::error(
                KernelErrorCode::ResourceExhausted,
                "run store capacity is exhausted",
            ),
            rusqlite::ErrorCode::ConstraintViolation => state::error(
                KernelErrorCode::Internal,
                "durable uniqueness constraint rejected the batch",
            ),
            _ => state::error(KernelErrorCode::Unavailable, "run store engine failed"),
        },
        _ => state::error(KernelErrorCode::Unavailable, "run store engine failed"),
    }
}

/// A failed COMMIT leaves the outcome unknown: reconcile by operation_id.
pub(super) fn map_commit(_cause: rusqlite::Error) -> KernelError {
    state::error(
        KernelErrorCode::CommitUnknown,
        "commit outcome is unknown; reconcile by operation_id",
    )
}

impl RunStore for SqliteRunStore {
    fn admit<'a>(&'a self, request: AdmitRun) -> BoxFuture<'a, Result<RunLease, KernelError>> {
        Box::pin(async move {
            let turn_id = request.turn_id.clone();
            self.write_turn(
                &turn_id,
                move |state| write::admit(state, request),
                |_, _| Ok(()),
            )
        })
    }

    fn resume<'a>(&'a self, request: ResumeRun) -> BoxFuture<'a, Result<RunLease, KernelError>> {
        Box::pin(async move {
            let turn_id = request.turn_id.clone();
            self.write_turn(
                &turn_id,
                move |state| write::resume(state, request),
                |_, _| Ok(()),
            )
        })
    }

    fn load<'a>(&'a self, request: LoadRun) -> BoxFuture<'a, Result<RunSnapshot, KernelError>> {
        Box::pin(async move {
            let turn_id = request.turn_id.clone();
            self.read_turn(&turn_id, move |state| read::load(state, request))
        })
    }

    fn history<'a>(
        &'a self,
        query: HistoryQuery,
    ) -> BoxFuture<'a, Result<HistoryPage, KernelError>> {
        Box::pin(async move {
            let turn_id = query.turn_id.clone();
            self.read_turn(&turn_id, move |state| read::history(state, query))
        })
    }

    fn commit<'a>(
        &'a self,
        request: CommitFacts,
    ) -> BoxFuture<'a, Result<CommitReceipt, KernelError>> {
        Box::pin(async move {
            let turn_id = request.turn_id.clone();
            self.write_turn(
                &turn_id,
                move |state| write::commit(state, request),
                |_, _| Ok(()),
            )
        })
    }

    fn open_execution_gate<'a>(
        &'a self,
        request: OpenExecutionGate,
    ) -> BoxFuture<'a, Result<ExecutionPermit, KernelError>> {
        Box::pin(async move {
            let turn_id = request.turn_id.clone();
            let request_digest = request.request_digest.clone();
            self.write_turn(
                &turn_id,
                move |state| write::open_gate(state, request),
                move |transaction, permit| {
                    persist::persist_gate_record(transaction, permit, &request_digest)
                },
            )
        })
    }

    fn assert_pre_send_barrier<'a>(
        &'a self,
        request: BarrierRequest,
    ) -> BoxFuture<'a, Result<BarrierReceipt, KernelError>> {
        Box::pin(async move {
            let turn_id = request.turn_id.clone();
            self.read_turn(&turn_id, move |state| read::barrier(state, request))
        })
    }

    fn scan_recovery<'a>(
        &'a self,
        request: RecoveryScan,
    ) -> BoxFuture<'a, Result<RecoveryBatch, KernelError>> {
        Box::pin(async move {
            let mut guard = self.lock()?;
            let transaction = guard
                .transaction_with_behavior(TransactionBehavior::Deferred)
                .map_err(map_sqlite)?;
            let state = StoreState {
                turns: load::load_runs_overview(&transaction)?,
                ..StoreState::default()
            };
            read::recovery_scan(&state, request)
        })
    }

    fn scan_publishable<'a>(
        &'a self,
        request: PublishScan,
    ) -> BoxFuture<'a, Result<PublishBatch, KernelError>> {
        Box::pin(async move {
            let turn_id = request.turn_id.clone();
            self.read_turn(&turn_id, move |state| read::publish_scan(state, request))
        })
    }
}

impl ExecutionGrantMirrorWriter for SqliteRunStore {
    fn apply<'a>(
        &'a self,
        request: GrantMirrorWrite,
    ) -> BoxFuture<'a, Result<GrantMirrorReceipt, KernelError>> {
        Box::pin(async move {
            let turn_id = request.decision_request.turn_id.clone();
            self.write_turn(
                &turn_id,
                move |state| write::apply_mirror(state, request),
                |_, _| Ok(()),
            )
        })
    }
}

/// Shared-ownership wrapper: one `Arc<SqliteRunStore>` serves the RunStore
/// service slot while the concrete handle stays available for the restricted
/// grant-mirror writer and recovery coordinators.
pub struct SharedSqliteRunStore(pub Arc<SqliteRunStore>);

impl RunStore for SharedSqliteRunStore {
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
