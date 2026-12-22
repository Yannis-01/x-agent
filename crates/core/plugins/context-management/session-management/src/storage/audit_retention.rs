//! 定时清除过期审计，并保留仍被审批、产物归属或备份回执引用的证据。

use crate::storage::{SqliteStore, StorageResult};
use agent_runtime_activity::DetachedWrites;
use std::{fs::File, sync::Arc, time::Duration};
use tokio::{sync::watch, task::JoinHandle, time::MissedTickBehavior};

const CHECK_INTERVAL: Duration = Duration::from_secs(60);
const MAX_BATCH: usize = 128;

impl SqliteStore {
    /// 启动定时清理，使用宿主提供的写入闸门、实例锁和停机信号。
    pub fn spawn_audit_retention(
        self,
        mut stop: watch::Receiver<bool>,
        instance_lock: Arc<File>,
        writes: DetachedWrites,
    ) -> JoinHandle<()> {
        let store = self;
        tokio::spawn(async move {
            let mut ticks = tokio::time::interval(CHECK_INTERVAL);
            ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
            let mut shutdown = stop.clone();
            loop {
                tokio::select! {
                    biased;
                    _ = shutdown.wait_for(|stopped| *stopped) => return,
                    _ = ticks.tick() => {}
                }
                let Some(permit) = writes.wait_admit(&mut stop).await else {
                    return;
                };
                let store = store.clone();
                let stop = stop.clone();
                let lock = instance_lock.clone();
                // 阻塞事务完成前保留许可及实例锁，供维护与停机可靠排空。
                match tokio::task::spawn_blocking(move || {
                    let (_permit, _guard) = (permit, lock);
                    if *stop.borrow() || stop.has_changed().is_err() {
                        return Ok(0);
                    }
                    store.prune_expired_audit_records()
                })
                .await
                {
                    Ok(Ok(0)) => {}
                    Ok(Ok(pruned)) => {
                        agent_telemetry::event!(Debug, "expired audit batch pruned");
                        tracing::debug!(pruned, "expired audit batch pruned")
                    }
                    Ok(Err(_)) => {
                        agent_telemetry::event!(Warn, "audit retention transaction failed");
                        tracing::warn!("audit retention transaction failed")
                    }
                    Err(_) => {
                        agent_telemetry::event!(Warn, "audit retention worker failed");
                        tracing::warn!("audit retention worker failed")
                    }
                }
            }
        })
    }

    /// 使用 SQLite 时钟选取最早过期的一批。保留无法解释的旧时间戳及运行时仍引用的证据。
    pub fn prune_expired_audit_records(&self) -> StorageResult<usize> {
        self.with_transaction(|transaction| {
            // 手动备份的确认和发布 ID 永久绑定原产物，即使短期确认已过期。
            // 会话删除回执和恢复栅栏保存在独立存储，其审计可以按期删除。
            // 已完成的产物在删除前仍依赖审批证据验证归属，不能随 Turn 终态一同过期。
            // 插件切流结果未对账时保留确认审计，避免丢失可验证的原命令。
            Ok(transaction.execute(
                "DELETE FROM audit_records WHERE audit_id IN (
                    SELECT a.audit_id FROM audit_records a
                    WHERE a.retention_until GLOB '[0-9][0-9][0-9][0-9]-*'
                      AND a.action NOT IN ('backup.create', 'backup.publish')
                      AND julianday(a.retention_until) <= julianday('now')
                      AND NOT EXISTS (
                          SELECT 1 FROM plugin_admin_intents i
                          WHERE i.intent_key = a.trace_id AND i.resulting_revision IS NULL
                            AND i.rejection_code IS NULL
                            AND a.audit_id = 'plugin-admin:' || i.intent_key || ':confirmed'
                      )
                      AND NOT EXISTS (
                          SELECT 1 FROM approval_requests r JOIN turns t ON t.turn_id = r.turn_id
                          JOIN http_approval_bindings b ON b.approval_id = r.approval_id
                          JOIN sessions s ON s.session_id = r.session_id
                          JOIN workspaces w USING(workspace_id)
                          WHERE a.action = 'approval.respond' AND a.approval_id = r.approval_id
                            AND a.session_id = r.session_id AND a.turn_id = r.turn_id
                            AND a.subject_id = r.subject_id AND t.session_id = r.session_id
                            AND r.subject_id = w.owner_id
                            AND a.audit_id = 'approval-audit:' || r.approval_id
                            AND b.decision_idempotency_key IS NOT NULL
                            AND a.decision = r.decision AND a.details_digest = b.decision_digest
                            AND (
                                t.state NOT IN ('Completed', 'Cancelled', 'Failed')
                                OR (
                                    r.state = 'Approved' AND r.decision = 'approved'
                                    AND r.approval_id GLOB 'approval-turn-*'
                                    AND length(CAST(r.approval_id AS BLOB)) = 46
                                    AND substr(r.approval_id, 15) NOT GLOB '*[^0-9a-f]*'
                                    AND EXISTS (
                                        SELECT 1 FROM managed_artifact_invocations i
                                        WHERE i.turn_id = r.turn_id AND i.idempotency_key = r.approval_id
                                          AND i.plugin_id = r.plugin_id AND i.kind IN ('Tool', 'Executor')
                                          AND i.phase = 'Completed' AND i.side_effect_state = 'Completed'
                                          AND i.request_digest = r.parameter_digest
                                          AND length(CAST(i.request_digest AS BLOB)) = 64
                                          AND i.request_digest NOT GLOB '*[^0-9a-f]*'
                                          AND length(CAST(i.invocation_id AS BLOB)) = 64
                                          AND i.invocation_id NOT GLOB '*[^0-9a-f]*'
                                          AND i.result_reference = 'artifact:' || i.invocation_id || ':' || i.request_digest
                                    )
                                )
                            )
                      )
                    ORDER BY julianday(a.retention_until), a.audit_id
                    LIMIT ?1
                )",
                [MAX_BATCH],
            )?)
        })
    }
}
