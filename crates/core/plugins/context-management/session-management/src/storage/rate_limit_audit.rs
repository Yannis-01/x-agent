//! 持久记录关键限流结果。只存已认证主体、可验证的资源范围和脱敏摘要。

use crate::storage::{SqliteStore, StorageResult};
use rusqlite::params;

pub struct RateLimitRejectionAudit<'a> {
    pub id: &'a str,
    pub trace_id: &'a str,
    pub occurred_unix_seconds: i64,
    pub owner_id: &'a str,
    pub device_id: Option<&'a str>,
    pub channel: &'a str,
    pub session_id: Option<&'a str>,
    pub turn_id: Option<&'a str>,
    pub plugin_id: Option<&'a str>,
    pub details_digest: &'a str,
}

impl SqliteStore {
    pub fn record_rate_limit_rejection(
        &self,
        sample: RateLimitRejectionAudit<'_>,
    ) -> StorageResult<()> {
        self.with_durable_immediate_write_transaction(|transaction| {
            // 令牌桶可能在业务端点检查前拒绝。审计只引用仍属于当前主体的资源，
            // 不能把尚未授权的路径参数写成真实的跨主体关联。
            transaction.execute(
                "WITH owned_turn AS (
                    SELECT t.turn_id, t.session_id FROM turns t JOIN sessions s USING(session_id)
                    JOIN workspaces w USING(workspace_id)
                    WHERE t.turn_id=?7 AND w.owner_id=?3 AND (?6 IS NULL OR t.session_id=?6)
                 ), owned_session AS (
                    SELECT s.session_id FROM sessions s JOIN workspaces w USING(workspace_id)
                    WHERE s.session_id=?6 AND w.owner_id=?3
                 )
                 INSERT INTO audit_records(audit_id, occurred_at, trace_id, request_id, subject_id,
                     device_id, session_id, turn_id, plugin_id, action, resource, decision,
                     details_digest, retention_until)
                 VALUES (?1, strftime('%Y-%m-%dT%H:%M:%SZ',?10,'unixepoch'), ?2, ?1, ?3, ?4,
                     COALESCE((SELECT session_id FROM owned_turn), (SELECT session_id FROM owned_session)),
                     (SELECT turn_id FROM owned_turn),
                     (SELECT plugin_id FROM plugin_versions WHERE plugin_id=?8 LIMIT 1),
                     'rate_limit.reject', ?5, 'denied', ?9,
                     strftime('%Y-%m-%dT%H:%M:%SZ',?10,'unixepoch','+90 days'))",
                params![sample.id, sample.trace_id, sample.owner_id, sample.device_id, sample.channel,
                    sample.session_id, sample.turn_id, sample.plugin_id, sample.details_digest, sample.occurred_unix_seconds],
            )?;
            Ok(())
        })
    }
}
