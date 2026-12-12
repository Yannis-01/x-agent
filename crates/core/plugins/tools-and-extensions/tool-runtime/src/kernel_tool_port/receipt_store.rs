//! Durable receipt and one-time permit acceptance store of the ToolPort
//! adapter (adapters_and_migration.md 3.4, commit_and_recovery.md 3.6/3.7).
//!
//! One SQLite row per permit_id records the execution acceptance and, once
//! settled, the trustworthy receipt. The primary key on permit_id makes the
//! acceptance atomic and durable: a replayed permit — in this process or after
//! a restart — finds the existing row and never re-enters the tool body. This
//! is the execution-domain dedup the design requires; it does not change grant
//! eligibility, which remains owned by the RunStore commit gate.
//!
//! Receipt states are kept distinct: Pending (in flight), Confirmed (proven
//! outcome), NotExecuted (proven not executed) and Unknown (crossed gate, no
//! trustworthy evidence). Unknown never means not-executed.

use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use chrono::{SecondsFormat, Utc};
use core_contracts::agent_kernel::{
    Digest, DigestAlgorithm, KernelError, KernelErrorCode, ToolOutcome,
};
use rusqlite::{Connection, ErrorCode, OptionalExtension, TransactionBehavior, params};

/// Lifecycle state of one permit acceptance / receipt row.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReceiptState {
    /// Execution accepted; the tool body is still in flight.
    Pending,
    /// A trustworthy receipt proves the outcome.
    Confirmed,
    /// Trustworthy evidence proves the tool was not executed.
    NotExecuted,
    /// The gate was crossed but no trustworthy evidence is available.
    Unknown,
}

impl ReceiptState {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Confirmed => "confirmed",
            Self::NotExecuted => "not_executed",
            Self::Unknown => "unknown",
        }
    }

    fn parse(value: &str) -> Result<Self, KernelError> {
        match value {
            "pending" => Ok(Self::Pending),
            "confirmed" => Ok(Self::Confirmed),
            "not_executed" => Ok(Self::NotExecuted),
            "unknown" => Ok(Self::Unknown),
            _ => Err(KernelError::new(
                KernelErrorCode::Internal,
                "receipt row carries an unrecognized state",
            )),
        }
    }

    /// Whether the row holds a settled trustworthy receipt.
    pub const fn is_settled(self) -> bool {
        matches!(self, Self::Confirmed | Self::NotExecuted)
    }
}

/// One durable acceptance / receipt row.
#[derive(Clone, Debug)]
pub struct ReceiptRow {
    /// Permit the execution was accepted under.
    pub permit_id: String,
    /// Executed call.
    pub call_id: String,
    /// Owning execution attempt.
    pub run_id: String,
    /// Owning logical Turn.
    pub turn_id: String,
    /// Optional idempotency key used at execution.
    pub idempotency_key: Option<String>,
    /// Lifecycle state.
    pub state: ReceiptState,
    /// Receipt identity, present once settled.
    pub receipt_id: Option<String>,
    /// Proven outcome, present once settled.
    pub outcome: Option<ToolOutcome>,
    /// Receipt digest, present once settled.
    pub receipt_digest: Option<Digest>,
}

/// Result of attempting to accept a permit for execution.
#[derive(Clone, Debug)]
pub enum Acceptance {
    /// The permit was accepted for the first time; the caller may execute.
    Accepted,
    /// The permit was already accepted; the caller must not execute again.
    Existing(Box<ReceiptRow>),
}

/// A settled receipt written by the execution worker.
#[derive(Clone, Debug)]
pub struct SettledReceipt {
    /// Terminal state: Confirmed, NotExecuted or Unknown.
    pub state: ReceiptState,
    /// Receipt identity; required for Confirmed/NotExecuted.
    pub receipt_id: Option<String>,
    /// Proven outcome; required for Confirmed/NotExecuted.
    pub outcome: Option<ToolOutcome>,
    /// Receipt digest; required for Confirmed/NotExecuted.
    pub receipt_digest: Option<Digest>,
}

/// Durable SQLite receipt store. Each instance owns one connection; the mutex
/// serializes access. Multiple instances over one file are serialized by
/// SQLite's write lock and the durable primary key.
pub struct SqliteReceiptStore {
    connection: Mutex<Connection>,
}

impl SqliteReceiptStore {
    /// Opens (or creates) the durable receipt store at `path`.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, KernelError> {
        let mut connection = Connection::open(path).map_err(map_sqlite)?;
        configure(&mut connection, true)?;
        initialize(&mut connection)?;
        Ok(Self { connection: Mutex::new(connection) })
    }

    /// Opens a private in-memory store; useful for tests without durability.
    pub fn open_in_memory() -> Result<Self, KernelError> {
        let mut connection = Connection::open_in_memory().map_err(map_sqlite)?;
        configure(&mut connection, false)?;
        initialize(&mut connection)?;
        Ok(Self { connection: Mutex::new(connection) })
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>, KernelError> {
        self.connection.lock().map_err(|_| {
            KernelError::new(KernelErrorCode::Internal, "receipt store lock is poisoned")
        })
    }

    /// Accepts a permit for execution at most once. A replay returns the
    /// existing row instead of admitting a second execution.
    pub fn accept(
        &self,
        permit_id: &str,
        call_id: &str,
        run_id: &str,
        turn_id: &str,
        idempotency_key: Option<&str>,
    ) -> Result<Acceptance, KernelError> {
        let guard = self.lock()?;
        let accepted_at = now();
        let insert = guard.execute(
            "INSERT INTO kernel_tool_receipt
                (permit_id, call_id, run_id, turn_id, idempotency_key, state, accepted_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 'pending', ?6)",
            params![permit_id, call_id, run_id, turn_id, idempotency_key, accepted_at],
        );
        match insert {
            Ok(_) => Ok(Acceptance::Accepted),
            Err(rusqlite::Error::SqliteFailure(failure, _))
                if failure.code == ErrorCode::ConstraintViolation =>
            {
                let row = read_row(&guard, permit_id)?
                    .ok_or_else(|| internal("acceptance conflict without a row"))?;
                Ok(Acceptance::Existing(Box::new(row)))
            }
            Err(cause) => Err(map_sqlite(cause)),
        }
    }

    /// Settles a pending acceptance with its trustworthy receipt or Unknown.
    /// An already settled row is never overwritten.
    pub fn settle(
        &self,
        permit_id: &str,
        settled: &SettledReceipt,
    ) -> Result<(), KernelError> {
        let guard = self.lock()?;
        let outcome_json = match &settled.outcome {
            Some(outcome) => Some(serde_json::to_string(outcome).map_err(|_| {
                internal("receipt outcome serialization failed")
            })?),
            None => None,
        };
        let digest_value = settled.receipt_digest.as_ref().map(|digest| digest.value.clone());
        let settled_at = now();
        guard.execute(
            "UPDATE kernel_tool_receipt
                SET state = ?2, receipt_id = ?3, outcome_json = ?4,
                    receipt_digest = ?5, settled_at = ?6
              WHERE permit_id = ?1 AND state = 'pending'",
            params![
                permit_id,
                settled.state.as_str(),
                settled.receipt_id,
                outcome_json,
                digest_value,
                settled_at,
            ],
        )
        .map_err(map_sqlite)?;
        Ok(())
    }

    /// Reads one row by permit_id.
    pub fn query_by_permit(&self, permit_id: &str) -> Result<Option<ReceiptRow>, KernelError> {
        let guard = self.lock()?;
        read_row(&guard, permit_id)
    }

    /// Reads the latest row of one call, optionally narrowed by idempotency key.
    pub fn query_by_call(
        &self,
        call_id: &str,
        idempotency_key: Option<&str>,
    ) -> Result<Option<ReceiptRow>, KernelError> {
        let guard = self.lock()?;
        let mut statement = guard
            .prepare(
                "SELECT permit_id, call_id, run_id, turn_id, idempotency_key, state,
                        receipt_id, outcome_json, receipt_digest
                   FROM kernel_tool_receipt
                  WHERE call_id = ?1
                    AND (?2 IS NULL OR idempotency_key = ?2)
                  ORDER BY accepted_at DESC, permit_id DESC
                  LIMIT 1",
            )
            .map_err(map_sqlite)?;
        let row = statement
            .query_row(params![call_id, idempotency_key], row_from_sql)
            .optional()
            .map_err(map_sqlite)?;
        row.transpose()
    }
}

fn row_from_sql(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<ReceiptRow, KernelError>> {
    let permit_id: String = row.get(0)?;
    let call_id: String = row.get(1)?;
    let run_id: String = row.get(2)?;
    let turn_id: String = row.get(3)?;
    let idempotency_key: Option<String> = row.get(4)?;
    let state_text: String = row.get(5)?;
    let receipt_id: Option<String> = row.get(6)?;
    let outcome_json: Option<String> = row.get(7)?;
    let receipt_digest: Option<String> = row.get(8)?;
    Ok((|| {
        let state = ReceiptState::parse(&state_text)?;
        let outcome = match outcome_json {
            Some(text) => Some(serde_json::from_str::<ToolOutcome>(&text).map_err(|_| {
                internal("receipt outcome deserialization failed")
            })?),
            None => None,
        };
        let receipt_digest = match receipt_digest {
            Some(value) => Some(
                Digest::new(DigestAlgorithm::Sha256Rfc8785, value)
                    .map_err(|_| internal("receipt digest is not canonical"))?,
            ),
            None => None,
        };
        Ok(ReceiptRow {
            permit_id,
            call_id,
            run_id,
            turn_id,
            idempotency_key,
            state,
            receipt_id,
            outcome,
            receipt_digest,
        })
    })())
}

fn read_row(
    connection: &Connection,
    permit_id: &str,
) -> Result<Option<ReceiptRow>, KernelError> {
    let mut statement = connection
        .prepare(
            "SELECT permit_id, call_id, run_id, turn_id, idempotency_key, state,
                    receipt_id, outcome_json, receipt_digest
               FROM kernel_tool_receipt
              WHERE permit_id = ?1",
        )
        .map_err(map_sqlite)?;
    let row = statement
        .query_row(params![permit_id], row_from_sql)
        .optional()
        .map_err(map_sqlite)?;
    row.transpose()
}

fn configure(connection: &mut Connection, wal: bool) -> Result<(), KernelError> {
    connection.busy_timeout(Duration::from_secs(5)).map_err(map_sqlite)?;
    if wal {
        let mode: String = connection
            .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
            .map_err(map_sqlite)?;
        if mode != "wal" {
            return Err(KernelError::new(
                KernelErrorCode::Unavailable,
                "receipt store requires write-ahead logging",
            ));
        }
    }
    connection.pragma_update(None, "synchronous", "FULL").map_err(map_sqlite)?;
    Ok(())
}

fn initialize(connection: &mut Connection) -> Result<(), KernelError> {
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(map_sqlite)?;
    transaction
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS kernel_tool_receipt (
                permit_id       TEXT PRIMARY KEY NOT NULL,
                call_id         TEXT NOT NULL,
                run_id          TEXT NOT NULL,
                turn_id         TEXT NOT NULL,
                idempotency_key TEXT,
                state           TEXT NOT NULL
                    CHECK (state IN ('pending','confirmed','not_executed','unknown')),
                receipt_id      TEXT,
                outcome_json    TEXT,
                receipt_digest  TEXT,
                accepted_at     TEXT NOT NULL,
                settled_at      TEXT
            );
            CREATE INDEX IF NOT EXISTS kernel_tool_receipt_call
                ON kernel_tool_receipt (call_id);
            CREATE INDEX IF NOT EXISTS kernel_tool_receipt_idem
                ON kernel_tool_receipt (idempotency_key);",
        )
        .map_err(map_sqlite)?;
    transaction.commit().map_err(|_| {
        KernelError::new(
            KernelErrorCode::CommitUnknown,
            "receipt store schema commit outcome is unknown",
        )
    })?;
    Ok(())
}

fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn internal(message: &str) -> KernelError {
    KernelError::new(KernelErrorCode::Internal, message)
}

fn map_sqlite(cause: rusqlite::Error) -> KernelError {
    match &cause {
        rusqlite::Error::SqliteFailure(failure, _) => match failure.code {
            ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked => KernelError::new(
                KernelErrorCode::Unavailable,
                "receipt store write domain is busy",
            ),
            ErrorCode::DiskFull => KernelError::new(
                KernelErrorCode::ResourceExhausted,
                "receipt store capacity is exhausted",
            ),
            _ => KernelError::new(KernelErrorCode::Unavailable, "receipt store engine failed"),
        },
        _ => KernelError::new(KernelErrorCode::Unavailable, "receipt store engine failed"),
    }
}
