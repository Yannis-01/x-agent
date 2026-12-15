//! Durable progress for the host's transcript projection.

use agent_core_spec::TurnId;
use agent_core_spec::agent_kernel::{
    CommitSeq, ConfirmedInputRef, DurableFact, KernelError, KernelErrorCode, RunId,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::{SqliteRunStore, codec, load, map_commit, map_sqlite};

fn exported_through(connection: &Connection, turn_id: &TurnId) -> Result<i64, KernelError> {
    connection
        .query_row(
            "SELECT exported_through FROM kernel_transcript_export_checkpoint WHERE turn_id = ?1",
            [turn_id.as_str()],
            |row| row.get(0),
        )
        .optional()
        .map(|value| value.unwrap_or_default())
        .map_err(map_sqlite)
}

impl SqliteRunStore {
    /// Returns the last contiguous commit sequence processed by the host's
    /// transcript exporter, or sequence zero if it has no checkpoint.
    pub fn transcript_export_checkpoint(&self, turn_id: &TurnId) -> Result<CommitSeq, KernelError> {
        let connection = self.lock()?;
        codec::counter_from_sql(exported_through(&connection, turn_id)?).map(CommitSeq)
    }

    /// Finds the durable conversation binding from the Run's admission record.
    /// A legacy admission without a confirmed input returns `None`.
    pub fn transcript_export_input(
        &self,
        turn_id: &TurnId,
        run_id: &RunId,
    ) -> Result<Option<ConfirmedInputRef>, KernelError> {
        let connection = self.lock()?;
        let mut statement = connection
            .prepare(&format!(
                "SELECT {} FROM kernel_fact
                 WHERE turn_id = ?1 AND run_id = ?2 ORDER BY commit_seq LIMIT 1",
                load::FACT_FIELDS,
            ))
            .map_err(map_sqlite)?;
        let mut rows = statement
            .query(params![turn_id.as_str(), run_id.as_str()])
            .map_err(map_sqlite)?;
        let row = rows.next().map_err(map_sqlite)?.ok_or_else(|| {
            KernelError::new(KernelErrorCode::NotReady, "Run admission is unavailable")
        })?;
        match load::decode_fact(row, turn_id)?.fact {
            DurableFact::RunAdmitted {
                confirmed_input, ..
            } => Ok(confirmed_input),
            _ => Err(KernelError::new(
                KernelErrorCode::NotReady,
                "first Run fact is not admission",
            )),
        }
    }

    /// Lists Turns with committed facts beyond the transcript checkpoint.
    /// The caller can restart the scan from the beginning after one sweep.
    pub fn pending_transcript_exports(
        &self,
        after: Option<&TurnId>,
        limit: u32,
    ) -> Result<Vec<(TurnId, CommitSeq)>, KernelError> {
        let connection = self.lock()?;
        let mut statement = connection
            .prepare(
                "SELECT turn_id, pending_through FROM kernel_transcript_export_checkpoint
                 WHERE turn_id > ?1 AND pending_through > exported_through
                 ORDER BY turn_id LIMIT ?2",
            )
            .map_err(map_sqlite)?;
        let mut rows = statement
            .query(params![after.map_or("", TurnId::as_str), limit])
            .map_err(map_sqlite)?;
        let mut turns = Vec::new();
        while let Some(row) = rows.next().map_err(map_sqlite)? {
            let turn_id = TurnId::new(row.get::<_, String>(0).map_err(map_sqlite)?);
            let sequence = codec::counter_from_sql(row.get(1).map_err(map_sqlite)?)?;
            turns.push((turn_id, CommitSeq(sequence)));
        }
        Ok(turns)
    }

    /// Checkpoints one processed fact. A host must call this only after a
    /// required transcript append is confirmed, or after deciding the fact
    /// needs no transcript entry. Duplicate acknowledgments are harmless.
    pub fn checkpoint_transcript_fact(
        &self,
        turn_id: &TurnId,
        seq: CommitSeq,
    ) -> Result<(), KernelError> {
        let seq = codec::counter_to_sql(seq.0)?;
        if seq == 0 {
            return Err(KernelError::new(
                KernelErrorCode::InvalidInput,
                "invalid export sequence",
            ));
        }
        let mut connection = self.lock()?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(map_sqlite)?;
        let current = exported_through(&transaction, turn_id)?;
        if seq <= current {
            return Ok(());
        }
        if current.checked_add(1) != Some(seq) {
            return Err(KernelError::new(
                KernelErrorCode::RevisionConflict,
                "transcript checkpoint would skip a commit sequence",
            ));
        }
        let exists = transaction
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM kernel_fact WHERE turn_id = ?1 AND commit_seq = ?2)",
                params![turn_id.as_str(), seq],
                |row| row.get::<_, bool>(0),
            )
            .map_err(map_sqlite)?;
        if !exists {
            return Err(KernelError::new(
                KernelErrorCode::NotReady,
                "export fact is not committed",
            ));
        }
        let updated = transaction
            .execute(
                "UPDATE kernel_transcript_export_checkpoint SET exported_through = ?2
                 WHERE turn_id = ?1",
                params![turn_id.as_str(), seq],
            )
            .map_err(map_sqlite)?;
        if updated != 1 {
            return Err(KernelError::new(
                KernelErrorCode::NotReady,
                "export checkpoint is unavailable",
            ));
        }
        transaction.commit().map_err(map_commit)
    }
}
