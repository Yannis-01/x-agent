//! 有界扫描暂停槽。检查点正文只在当前行的受信任验证中使用。

use super::{
    CHECKPOINT_COLUMNS, MAX_CHECKPOINT_BYTES, RENEWABLE_ROWS, SqliteStore, StorageResult,
    StoredApprovalCheckpoint, params, read_checkpoint,
};

const CANDIDATE_WINDOW: usize = 16;

#[cfg(test)]
#[path = "../../../../tests/unit/storage/checkpoints/renewal/candidates/tests.rs"]
mod tests;

pub use authorization_and_approval_contracts::{ApprovalRenewalCandidate, ApprovalRenewalPage};

impl SqliteStore {
    /// 查询与续期写入共用暂停、版本和审批绑定条件。宿主额外验证签名及原期限。
    pub fn approval_renewal_candidates(
        &self,
        after: Option<&str>,
        mut verify: impl FnMut(&str, &StoredApprovalCheckpoint) -> bool,
    ) -> StorageResult<ApprovalRenewalPage> {
        self.with_read_transaction(|db| {
            let mut query = db.prepare(&format!(
                "SELECT {CHECKPOINT_COLUMNS}, a.approval_id, t.state_version {RENEWABLE_ROWS}
                 AND t.turn_id > ?1 AND length(CAST(c.checkpoint_json AS BLOB)) <= ?2
                 ORDER BY t.turn_id LIMIT ?3"
            ))?;
            let mut rows = query.query(params![
                after.unwrap_or_default(),
                MAX_CHECKPOINT_BYTES,
                CANDIDATE_WINDOW + 1
            ])?;
            let mut candidates = Vec::new();
            let mut position = None;
            for _ in 0..CANDIDATE_WINDOW {
                let Some(row) = rows.next()? else {
                    return Ok(ApprovalRenewalPage {
                        candidates,
                        next_after: None,
                    });
                };
                let approval_id: String = row.get(7)?;
                let checkpoint = read_checkpoint(row)?;
                position = Some(checkpoint.turn_id.clone());
                if verify(&approval_id, &checkpoint) {
                    candidates.push(ApprovalRenewalCandidate {
                        approval_id,
                        session_id: checkpoint.session_id,
                        turn_id: checkpoint.turn_id,
                        turn_state_version: row.get(8)?,
                    });
                }
            }
            // 继续位置属于实际扫描行。过滤后这一页可以为空，仍可能存在下一页。
            let next_after = if rows.next()?.is_some() {
                position
            } else {
                None
            };
            Ok(ApprovalRenewalPage {
                candidates,
                next_after,
            })
        })
    }
}
