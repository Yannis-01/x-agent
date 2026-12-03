//! 运行时的阶段迁移和最终输出提交。

use crate::storage::turn_state::{
    write_transition, write_transition_with_output, write_turn_and_promote_with_model_error,
};
use crate::storage::{SqliteStore, StorageError, StorageResult, TurnWrite};
use core_contracts::PublicModelError;
use rusqlite::params;
use sha2::{Digest, Sha256};

mod context;

impl SqliteStore {
    /// 保存运行阶段或失败终态，失败时一起提交下一项的执行槽。
    pub fn commit_runtime_turn_state(
        &self,
        transition: TurnWrite<'_>,
        promotion: Option<TurnWrite<'_>>,
    ) -> StorageResult<()> {
        self.commit_runtime_transition_inner(transition, promotion, None)
    }

    pub(super) fn commit_runtime_turn_with_model_error(
        &self,
        transition: TurnWrite<'_>,
        promotion: Option<TurnWrite<'_>>,
        error: PublicModelError,
    ) -> StorageResult<()> {
        if transition.after.state != "Failed" {
            return Err(StorageError::TurnConflict);
        }
        let model_error = serde_json::to_string(&error)
            .map_err(|_| StorageError::Recovery("could not serialize public model error".into()))?;
        self.commit_runtime_transition_inner(transition, promotion, Some(&model_error))
    }

    fn commit_runtime_transition_inner(
        &self,
        transition: TurnWrite<'_>,
        promotion: Option<TurnWrite<'_>>,
        model_error_json: Option<&str>,
    ) -> StorageResult<()> {
        let event = match (transition.before.state, transition.after.state, promotion) {
            ("Running", "WaitingApproval", None) => "TurnWaitingApproval",
            ("WaitingApproval", "Running", None) => "TurnResumed",
            ("Running", "Failed", _) => "TurnFailed",
            ("Running" | "WaitingApproval", "Suspended", None) => "TurnSuspended",
            _ => return Err(StorageError::TurnConflict),
        };
        self.with_transaction(|transaction| {
            write_turn_and_promote_with_model_error(
                transaction,
                transition,
                promotion,
                event,
                model_error_json,
            )
        })
    }

    /// 运行时按已取得的 Turn 版本提交输出、终态、事件及队首接替。
    pub fn commit_turn_completion(
        &self,
        transition: TurnWrite<'_>,
        promotion: Option<TurnWrite<'_>>,
        output_json: Option<&str>,
    ) -> StorageResult<()> {
        if !matches!(transition.before.state, "Running" | "Committing")
            || transition.after.state != "Completed"
            || promotion.is_some_and(|next| {
                next.session_id != transition.session_id
                    || next.before.state != "Admitted"
                    || next.after.state != "Running"
            })
        {
            return Err(StorageError::TurnConflict);
        }
        self.with_transaction(|transaction| {
            let output_id = if let Some(content) = output_json {
                let id = format!(
                    "{}:assistant:{}",
                    transition.turn_id, transition.after.version
                );
                let digest = format!("{:x}", Sha256::digest(content));
                let inserted = transaction.execute(
                    "INSERT INTO messages(message_id, session_id, branch_id, turn_id, role,
                        content_json, content_digest, created_at)
                     SELECT ?1, session_id, branch_id, turn_id, 'assistant', ?4, ?5,
                         strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
                     FROM turns WHERE turn_id = ?2 AND session_id = ?3",
                    params![
                        id,
                        transition.turn_id,
                        transition.session_id,
                        content,
                        digest
                    ],
                )?;
                if inserted != 1 {
                    return Err(StorageError::TurnConflict);
                }
                Some(id)
            } else {
                None
            };
            write_transition_with_output(
                transaction,
                transition,
                "TurnCompleted",
                output_id.as_deref(),
            )?;
            if let Some(promotion) = promotion {
                write_transition(transaction, promotion, "TurnStarted")?;
            }
            Ok(())
        })
    }
}
