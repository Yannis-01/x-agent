//! Embedded migration ledger of the durable RunStore.
//!
//! Every migration is applied inside one BEGIN IMMEDIATE transaction together
//! with its ledger row; reopening verifies the recorded checksum and refuses a
//! changed history instead of silently re-applying it.

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::super::state::{error, now_timestamp};
use crate::digest;
use agent_core_spec::agent_kernel::{KernelError, KernelErrorCode};

/// Ordered embedded migrations: (version, description, SQL).
const MIGRATIONS: &[(i64, &str, &str)] = &[
    (
        1,
        "run_store",
        include_str!("../../migrations/0001_run_store.sql"),
    ),
    (
        2,
        "transcript_export",
        include_str!("../../migrations/0002_transcript_export.sql"),
    ),
];

/// Creates the ledger and applies every pending migration exactly once.
pub(super) fn initialize(connection: &mut Connection) -> Result<(), KernelError> {
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS kernel_schema_migrations (
                 version     INTEGER PRIMARY KEY,
                 description TEXT NOT NULL,
                 checksum    TEXT NOT NULL,
                 applied_at  TEXT NOT NULL
             );",
        )
        .map_err(super::map_sqlite)?;
    for (version, description, sql) in MIGRATIONS {
        let checksum = digest::sha256_hex(sql.as_bytes());
        let recorded: Option<String> = connection
            .query_row(
                "SELECT checksum FROM kernel_schema_migrations WHERE version = ?1",
                params![version],
                |row| row.get(0),
            )
            .optional()
            .map_err(super::map_sqlite)?;
        match recorded {
            Some(stored) if stored == checksum => {}
            Some(_) => {
                return Err(error(
                    KernelErrorCode::SchemaUnsupported,
                    "durable migration history disagrees with the embedded schema",
                ));
            }
            None => {
                let transaction = connection
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(super::map_sqlite)?;
                transaction.execute_batch(sql).map_err(super::map_sqlite)?;
                transaction
                    .execute(
                        "INSERT INTO kernel_schema_migrations
                             (version, description, checksum, applied_at)
                         VALUES (?1, ?2, ?3, ?4)",
                        params![version, description, checksum, now_timestamp().0],
                    )
                    .map_err(super::map_sqlite)?;
                transaction.commit().map_err(super::map_commit)?;
            }
        }
    }
    Ok(())
}
