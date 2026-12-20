//! Kernel-scoped approval records for the AgentKernel PolicyService adapter.
//!
//! The session-bound `RuntimeApprovalStore` (session-management `SqliteStore`)
//! cannot be driven by kernel Turn/Run/Call DTOs: its `active_turn_version`
//! requires a live session turn (`turns JOIN sessions JOIN workspaces`), and
//! storage_and_policy.md 1.2 forbids merging the execution domain into the
//! session domain. This ledger therefore keeps the approval truth keyed by the
//! kernel `approval_id`, reusing the same SQLite infrastructure and the
//! approval-binding / decision-idempotency / terminal-state record pattern.

use std::collections::HashMap;
use std::sync::Mutex;

use agent_runtime_contracts::agent_kernel::PolicyDecisionRequest;
use core_contracts::ApprovalId;
use core_contracts::agent_kernel::{KernelError, KernelErrorCode, Timestamp};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

/// Approval lifecycle truth owned by the policy adapter.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ApprovalState {
    /// Awaiting an answer; never executable.
    Pending,
    /// Approved; a one-shot grant may be issued and mirrored.
    Approved,
    /// Denied by the user or policy; terminal.
    Denied,
    /// Cancelled by the requester; terminal.
    Cancelled,
    /// Expired before resolution; terminal.
    Expired,
    /// Revoked after approval; terminal.
    Revoked,
}

impl ApprovalState {
    /// Stable label used in persistence and mirror operation identities.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Denied => "denied",
            Self::Cancelled => "cancelled",
            Self::Expired => "expired",
            Self::Revoked => "revoked",
        }
    }

    fn parse(value: &str) -> Result<Self, KernelError> {
        match value {
            "pending" => Ok(Self::Pending),
            "approved" => Ok(Self::Approved),
            "denied" => Ok(Self::Denied),
            "cancelled" => Ok(Self::Cancelled),
            "expired" => Ok(Self::Expired),
            "revoked" => Ok(Self::Revoked),
            _ => Err(KernelError::new(
                KernelErrorCode::Internal,
                "approval record state is not readable",
            )),
        }
    }

    /// Terminal states never transition again; a late Allow cannot revive them.
    fn transition(self, target: Self) -> Result<(), KernelError> {
        if self == target {
            return Ok(());
        }
        let allowed = match self {
            Self::Pending => matches!(
                target,
                Self::Approved | Self::Denied | Self::Cancelled | Self::Expired | Self::Revoked
            ),
            Self::Approved => matches!(target, Self::Revoked | Self::Expired),
            _ => false,
        };
        if allowed {
            Ok(())
        } else {
            Err(KernelError::new(
                KernelErrorCode::ApprovalDenied,
                "approval already reached a terminal state; decision cannot change",
            ))
        }
    }
}

/// One durable approval record bound to the final decision request.
#[derive(Clone, Debug)]
pub struct ApprovalRecord {
    /// Session for public list/reply recovery.
    pub session_id: Option<String>,
    /// Canonical tool name for display after restart.
    pub tool_name: Option<String>,
    /// Kernel approval identity.
    pub approval_id: ApprovalId,
    /// The final-argument decision request the approval was raised for.
    pub request: PolicyDecisionRequest,
    /// Unix-second expiry of the approval window.
    pub expires_at: u64,
    /// Stable request time frozen at creation; reused for the ApprovalRef and
    /// grant issued_at so mirror replays are byte-identical.
    pub requested_at: Timestamp,
    /// Current lifecycle truth.
    pub state: ApprovalState,
    /// Idempotency key of the committed decision, if any.
    pub idempotency_key: Option<String>,
    /// Digest of the committed decision, if any.
    pub decision_digest: Option<String>,
    /// Feedback supplied with a user denial; surfaced to the model with the rejection.
    pub denial_message: Option<String>,
}

/// Kernel approval record port; the adapter owns the truth, the host picks the
/// backend (durable SQLite for production, in-memory for tests).
pub trait ApprovalLedger: Send + Sync {
    /// Persists a new Pending approval; a same-content replay is idempotent.
    fn create(&self, record: &ApprovalRecord) -> Result<(), KernelError>;
    /// Reads one approval record, or None when it does not exist.
    fn load(&self, approval_id: &ApprovalId) -> Result<Option<ApprovalRecord>, KernelError>;
    /// Commits a decision with terminal-state protection and idempotent replay.
    fn decide(
        &self,
        approval_id: &ApprovalId,
        target: ApprovalState,
        idempotency_key: &str,
        decision_digest: &str,
        denial_message: Option<&str>,
    ) -> Result<(), KernelError>;
}

fn poisoned() -> KernelError {
    KernelError::new(
        KernelErrorCode::Internal,
        "approval ledger lock is poisoned",
    )
}

/// In-memory approval ledger for tests and non-durable assembly.
#[derive(Default)]
pub struct MemoryApprovalLedger {
    records: Mutex<HashMap<ApprovalId, ApprovalRecord>>,
}

impl MemoryApprovalLedger {
    /// Creates an empty ledger.
    pub fn new() -> Self {
        Self::default()
    }
}

impl ApprovalLedger for MemoryApprovalLedger {
    fn create(&self, record: &ApprovalRecord) -> Result<(), KernelError> {
        let mut records = self.records.lock().map_err(|_| poisoned())?;
        if let Some(existing) = records.get(&record.approval_id) {
            if existing.request == record.request && existing.expires_at == record.expires_at {
                return Ok(());
            }
            return Err(KernelError::new(
                KernelErrorCode::IdempotencyConflict,
                "approval id reused with different content",
            ));
        }
        records.insert(record.approval_id.clone(), record.clone());
        Ok(())
    }

    fn load(&self, approval_id: &ApprovalId) -> Result<Option<ApprovalRecord>, KernelError> {
        let records = self.records.lock().map_err(|_| poisoned())?;
        Ok(records.get(approval_id).cloned())
    }

    fn decide(
        &self,
        approval_id: &ApprovalId,
        target: ApprovalState,
        idempotency_key: &str,
        decision_digest: &str,
        denial_message: Option<&str>,
    ) -> Result<(), KernelError> {
        let mut records = self.records.lock().map_err(|_| poisoned())?;
        let record = records.get_mut(approval_id).ok_or_else(|| {
            KernelError::new(
                KernelErrorCode::ApprovalUnavailable,
                "approval record does not exist",
            )
        })?;
        record.state.transition(target)?;
        record.state = target;
        record.idempotency_key = Some(idempotency_key.to_string());
        record.decision_digest = Some(decision_digest.to_string());
        record.denial_message = denial_message.map(str::to_owned);
        Ok(())
    }
}

/// Durable SQLite approval ledger reusing the workspace rusqlite backend.
pub struct SqliteApprovalLedger {
    connection: Mutex<Connection>,
}

impl SqliteApprovalLedger {
    /// Opens (or creates) the durable ledger at `path`.
    pub fn open(path: impl AsRef<std::path::Path>) -> Result<Self, KernelError> {
        let connection = Connection::open(path).map_err(map_sqlite)?;
        initialize(&connection)?;
        Ok(Self {
            connection: Mutex::new(connection),
        })
    }

    /// Opens a private in-memory ledger.
    pub fn open_in_memory() -> Result<Self, KernelError> {
        let connection = Connection::open_in_memory().map_err(map_sqlite)?;
        initialize(&connection)?;
        Ok(Self {
            connection: Mutex::new(connection),
        })
    }

    /// Pending records, including durable display context, in stable identity order.
    pub fn pending(&self) -> Result<Vec<ApprovalRecord>, KernelError> {
        let ids: Vec<String> = {
            let guard = self.connection.lock().map_err(|_| poisoned())?;
            let mut query = guard.prepare("SELECT approval_id FROM kernel_approval_records WHERE state = 'pending' ORDER BY approval_id").map_err(map_sqlite)?;
            query
                .query_map([], |row| row.get(0))
                .map_err(map_sqlite)?
                .collect::<Result<_, _>>()
                .map_err(map_sqlite)?
        };
        ids.into_iter()
            .filter_map(|id| self.load(&ApprovalId::new(id)).transpose())
            .collect()
    }

    fn write<T>(
        &self,
        apply: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, KernelError>,
    ) -> Result<T, KernelError> {
        let mut guard = self.connection.lock().map_err(|_| poisoned())?;
        let transaction = guard
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(map_sqlite)?;
        let value = apply(&transaction)?;
        transaction.commit().map_err(map_sqlite)?;
        Ok(value)
    }
}

fn initialize(connection: &Connection) -> Result<(), KernelError> {
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS kernel_approval_records (
                 approval_id TEXT PRIMARY KEY,
                 turn_id TEXT NOT NULL,
                 run_id TEXT NOT NULL,
                 call_id TEXT NOT NULL,
                 request_json TEXT NOT NULL,
                 expires_at INTEGER NOT NULL,
                 state TEXT NOT NULL,
                 idempotency_key TEXT,
                 decision_digest TEXT,
                 requested_at TEXT NOT NULL,
                 denial_message TEXT
             );
             CREATE TABLE IF NOT EXISTS kernel_approval_presentations (
                 approval_id TEXT PRIMARY KEY,
                 session_id TEXT,
                 tool_name TEXT
             );",
        )
        .map_err(map_sqlite)?;
    // Ledgers created before denial feedback have no denial_message column.
    let columns: u64 = connection
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('kernel_approval_records') WHERE name = 'denial_message'",
            [],
            |row| row.get(0),
        )
        .map_err(map_sqlite)?;
    if columns == 0 {
        connection
            .execute(
                "ALTER TABLE kernel_approval_records ADD COLUMN denial_message TEXT",
                [],
            )
            .map_err(map_sqlite)?;
    }
    Ok(())
}

fn map_sqlite(_cause: rusqlite::Error) -> KernelError {
    KernelError::new(
        KernelErrorCode::PolicyUnavailable,
        "approval ledger engine failed",
    )
}

fn encode_request(request: &PolicyDecisionRequest) -> Result<String, KernelError> {
    serde_json::to_string(request).map_err(|_| {
        KernelError::new(
            KernelErrorCode::Internal,
            "approval request encoding failed",
        )
    })
}

fn decode_request(text: &str) -> Result<PolicyDecisionRequest, KernelError> {
    serde_json::from_str(text).map_err(|_| {
        KernelError::new(
            KernelErrorCode::Internal,
            "approval request is not readable",
        )
    })
}

fn row_to_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<ApprovalRecord> {
    let approval_id: String = row.get(0)?;
    let request_json: String = row.get(4)?;
    let expires_at: i64 = row.get(5)?;
    let state: String = row.get(6)?;
    let idempotency_key: Option<String> = row.get(7)?;
    let decision_digest: Option<String> = row.get(8)?;
    let requested_at: String = row.get(9)?;
    let denial_message: Option<String> = row.get(10)?;
    let request = decode_request(&request_json).map_err(|_| {
        rusqlite::Error::InvalidParameterName("approval request is not readable".to_string())
    })?;
    let state = ApprovalState::parse(&state).map_err(|_| {
        rusqlite::Error::InvalidParameterName("approval state is not readable".to_string())
    })?;
    Ok(ApprovalRecord {
        session_id: row.get(11)?,
        tool_name: row.get(12)?,
        approval_id: ApprovalId::new(approval_id),
        request,
        expires_at: u64::try_from(expires_at).unwrap_or(0),
        requested_at: Timestamp(requested_at),
        state,
        idempotency_key,
        decision_digest,
        denial_message,
    })
}

impl ApprovalLedger for SqliteApprovalLedger {
    fn create(&self, record: &ApprovalRecord) -> Result<(), KernelError> {
        let request_json = encode_request(&record.request)?;
        let expires_at = i64::try_from(record.expires_at).map_err(|_| {
            KernelError::new(KernelErrorCode::InvalidInput, "approval expiry overflow")
        })?;
        self.write(|transaction| {
            let existing: Option<String> = transaction
                .query_row(
                    "SELECT request_json FROM kernel_approval_records WHERE approval_id = ?1",
                    params![record.approval_id.as_str()],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_sqlite)?;
            if let Some(previous) = existing {
                if previous == request_json {
                    return Ok(());
                }
                return Err(KernelError::new(
                    KernelErrorCode::IdempotencyConflict,
                    "approval id reused with different content",
                ));
            }
            transaction
                .execute(
                    "INSERT INTO kernel_approval_records
                        (approval_id, turn_id, run_id, call_id, request_json, expires_at, state,
                         idempotency_key, decision_digest, requested_at, denial_message)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    params![
                        record.approval_id.as_str(),
                        record.request.turn_id.as_str(),
                        record.request.run_id.as_str(),
                        record.request.call_id.as_str(),
                        request_json,
                        expires_at,
                        record.state.as_str(),
                        record.idempotency_key,
                        record.decision_digest,
                        record.requested_at.0,
                        record.denial_message,
                    ],
                )
                .map_err(map_sqlite)?;
            transaction.execute(
                "INSERT INTO kernel_approval_presentations (approval_id, session_id, tool_name) VALUES (?1, ?2, ?3)",
                params![record.approval_id.as_str(), record.session_id, record.tool_name],
            ).map_err(map_sqlite)?;
            Ok(())
        })
    }

    fn load(&self, approval_id: &ApprovalId) -> Result<Option<ApprovalRecord>, KernelError> {
        let guard = self.connection.lock().map_err(|_| poisoned())?;
        let record = guard
            .query_row(
                "SELECT approval_id, turn_id, run_id, call_id, request_json, expires_at, state,
                        idempotency_key, decision_digest, requested_at, denial_message,
                        (SELECT session_id FROM kernel_approval_presentations p WHERE p.approval_id = kernel_approval_records.approval_id),
                        (SELECT tool_name FROM kernel_approval_presentations p WHERE p.approval_id = kernel_approval_records.approval_id)
                 FROM kernel_approval_records WHERE approval_id = ?1",
                params![approval_id.as_str()],
                row_to_record,
            )
            .optional()
            .map_err(map_sqlite)?;
        Ok(record)
    }

    fn decide(
        &self,
        approval_id: &ApprovalId,
        target: ApprovalState,
        idempotency_key: &str,
        decision_digest: &str,
        denial_message: Option<&str>,
    ) -> Result<(), KernelError> {
        self.write(|transaction| {
            let current: Option<String> = transaction
                .query_row(
                    "SELECT state FROM kernel_approval_records WHERE approval_id = ?1",
                    params![approval_id.as_str()],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_sqlite)?;
            let Some(current) = current else {
                return Err(KernelError::new(
                    KernelErrorCode::ApprovalUnavailable,
                    "approval record does not exist",
                ));
            };
            let state = ApprovalState::parse(&current)?;
            state.transition(target)?;
            transaction
                .execute(
                    "UPDATE kernel_approval_records
                     SET state = ?2, idempotency_key = ?3, decision_digest = ?4, denial_message = ?5
                     WHERE approval_id = ?1",
                    params![
                        approval_id.as_str(),
                        target.as_str(),
                        idempotency_key,
                        decision_digest,
                        denial_message
                    ],
                )
                .map_err(map_sqlite)?;
            Ok(())
        })
    }
}
