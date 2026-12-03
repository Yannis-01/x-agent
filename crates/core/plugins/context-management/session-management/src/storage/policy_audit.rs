//! 自动授权决定的脱敏审计。审计去重不会缓存授权结果。

use crate::storage::{SqliteStore, StorageError, StorageResult};
pub use authorization_and_approval_contracts::{AutomaticPolicyDecision, PolicyEvaluationAudit};
use rusqlite::params;
use sha2::{Digest, Sha256};

impl SqliteStore {
    pub fn record_policy_evaluation(&self, audit: PolicyEvaluationAudit<'_>) -> StorageResult<()> {
        let decision = audit.decision.as_str();
        let now = i64::try_from(audit.now)
            .map_err(|_| StorageError::Conflict("policy audit time is invalid".into()))?;
        if ![audit.resource_digest, audit.binding_digest]
            .into_iter()
            .all(valid_digest)
        {
            return Err(StorageError::Conflict(
                "policy audit digest is invalid".into(),
            ));
        }
        let mut key = Sha256::new();
        key.update(b"codeagent.policy-evaluation.audit.v1\0");
        for field in [audit.request_id, audit.binding_digest, decision] {
            key.update((field.len() as u64).to_be_bytes());
            key.update(field.as_bytes());
        }
        let id = format!("policy:{:x}", key.finalize());
        self.with_durable_immediate_write_transaction(|transaction| {
            let inserted = transaction.execute(
                "INSERT INTO audit_records(audit_id,occurred_at,trace_id,request_id,subject_id,
                    session_id,turn_id,plugin_id,plugin_version,action,resource,decision,
                    details_digest,retention_until)
                 VALUES (?1,strftime('%Y-%m-%dT%H:%M:%SZ',?2,'unixepoch'),?3,?4,?5,?6,?7,?8,
                    ?9,'policy.evaluate',?10,?11,?12,strftime('%Y-%m-%dT%H:%M:%SZ',?2,'unixepoch','+90 days'))
                 ON CONFLICT(audit_id) DO NOTHING",
                params![id, now, audit.trace_id, audit.request_id, audit.subject_id, audit.session_id,
                    audit.turn_id, audit.plugin_id, audit.plugin_version, audit.resource_digest,
                    decision, audit.binding_digest],
            )?;
            if inserted == 1 {
                return Ok(());
            }
            // 请求重传保留第一次已提交的 Trace 和时间。绑定、决定或身份不同则不能冒用回执。
            let same: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM audit_records WHERE audit_id=?1 AND action='policy.evaluate'
                 AND request_id=?2 AND subject_id=?3 AND session_id=?4 AND turn_id=?5 AND plugin_id=?6
                 AND plugin_version=?7 AND resource=?8 AND decision=?9 AND details_digest=?10)",
                params![id, audit.request_id, audit.subject_id, audit.session_id, audit.turn_id,
                    audit.plugin_id, audit.plugin_version, audit.resource_digest, decision, audit.binding_digest],
                |row| row.get(0),
            )?;
            if !same {
                return Err(StorageError::Conflict("policy audit binding changed".into()));
            }
            Ok(())
        })
    }
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}
