use context_management_contracts::BoxFuture;
use context_management_contracts::session_management::session::MessageId;
use context_management_contracts::session_management::session::file_backup::DiffStats;
use context_management_contracts::session_management::session::session_history::{
    BackupService, CheckpointCtx, EffectRange, EffectRollbackReport, HistoryError,
    ReversibleEffect, SessionHistoryApi,
};
use core_contracts::SessionId;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

const LOG_TARGET: &str = "codeagent_session_history";
const PERSISTENCE_UNAVAILABLE: &str =
    "session-history persistence is not implemented; the effect is kept in memory only";

/// 可逆变更登记表：进程内保存各会话的变更、备份服务与检查点。转录落盘尚未接入。
///
/// 变更按登记顺序存放，`EffectRange` 的起止按该顺序中首尾命中 `from`、`to` 的变更截取。
#[derive(Clone)]
struct RegisteredEffect {
    id: u64,
    effect: ReversibleEffect,
}

#[derive(Default, Clone)]
pub struct SessionHistory {
    services: Arc<Mutex<HashMap<String, Arc<dyn BackupService>>>>,
    effects: Arc<Mutex<HashMap<SessionId, Vec<RegisteredEffect>>>>,
    next_effect_id: Arc<AtomicU64>,
    checkpoints: Arc<Mutex<HashMap<SessionId, Vec<CheckpointCtx>>>>,
}

impl SessionHistory {
    fn locked<T>(mutex: &Mutex<T>) -> Result<std::sync::MutexGuard<'_, T>, HistoryError> {
        mutex
            .lock()
            .map_err(|_| HistoryError::Io("session-history registry poisoned".to_string()))
    }

    /// 按登记顺序截取 `[from, to]` 内的变更下标；起止消息没有登记任何变更时为 `None`。
    fn locate_range(
        effects: &[RegisteredEffect],
        from: &MessageId,
        to: Option<&MessageId>,
    ) -> Option<(usize, usize)> {
        let start = effects
            .iter()
            .position(|registered| &registered.effect.message_id == from)?;
        let end = match to {
            Some(to) => effects
                .iter()
                .rposition(|registered| &registered.effect.message_id == to)?,
            None => effects.len().saturating_sub(1),
        };
        (start <= end).then_some((start, end))
    }

    fn copy_range(
        &self,
        session_id: &SessionId,
        from: &MessageId,
        to: Option<&MessageId>,
    ) -> Result<Vec<RegisteredEffect>, HistoryError> {
        let effects = Self::locked(&self.effects)?;
        Ok(effects
            .get(session_id)
            .and_then(|list| {
                Self::locate_range(list, from, to).map(|(start, end)| list[start..=end].to_vec())
            })
            .unwrap_or_default())
    }
}

impl SessionHistoryApi for SessionHistory {
    fn record_effect<'a>(
        &'a self,
        session_id: &'a SessionId,
        _message_id: MessageId,
        effect: ReversibleEffect,
    ) -> BoxFuture<'a, Result<(), HistoryError>> {
        Box::pin(async move {
            let id = self.next_effect_id.fetch_add(1, Ordering::Relaxed);
            Self::locked(&self.effects)?
                .entry(session_id.clone())
                .or_default()
                .push(RegisteredEffect { id, effect });
            // 内存登记已完成；转录落盘未接入，按契约以 Io 报告持久化失败而不阻塞编辑。
            tracing::warn!(target: LOG_TARGET, "session_history_effect_not_persisted");
            Err(HistoryError::Io(PERSISTENCE_UNAVAILABLE.to_string()))
        })
    }

    fn register_backup_service(&self, service: Box<dyn BackupService>) -> Result<(), HistoryError> {
        let key = service.service_key().to_string();
        let service: Arc<dyn BackupService> = Arc::from(service);
        let replaced = Self::locked(&self.services)?
            .insert(key.clone(), service)
            .is_some();
        if replaced {
            tracing::info!(target: LOG_TARGET, service_key = %key, "session_history_backup_service_replaced");
        }
        Ok(())
    }

    fn get_effects(
        &self,
        session_id: &SessionId,
        range: EffectRange,
    ) -> Result<Vec<ReversibleEffect>, HistoryError> {
        Ok(self
            .copy_range(session_id, &range.from, range.to.as_ref())?
            .into_iter()
            .map(|registered| registered.effect)
            .collect())
    }

    fn revert_effects<'a>(
        &'a self,
        session_id: &'a SessionId,
        from: MessageId,
        to: Option<MessageId>,
    ) -> BoxFuture<'a, Result<EffectRollbackReport, HistoryError>> {
        Box::pin(async move {
            let selected = self.copy_range(session_id, &from, to.as_ref())?;
            let services: Vec<Arc<dyn BackupService>> =
                Self::locked(&self.services)?.values().cloned().collect();
            let mut report = EffectRollbackReport::default();
            let mut reverted: Vec<u64> = Vec::new();
            // 后登记的变更先回退；单条失败只告警并计入 skipped，不中断其余回退。
            for registered in selected.iter().rev() {
                let effect = &registered.effect;
                let Some(service) = services
                    .iter()
                    .find(|service| service.service_key() == effect.service_key)
                else {
                    tracing::warn!(target: LOG_TARGET, service_key = %effect.service_key, "session_history_service_unknown");
                    report.skipped += 1;
                    continue;
                };
                match service.rollback(session_id, effect) {
                    Ok(result) => {
                        report.rolled_back += result.rolled_back;
                        report.skipped += result.skipped;
                        report.diff_stats =
                            merge_diff_stats(report.diff_stats.take(), result.diff_stats);
                        if result.rolled_back > 0 && result.skipped == 0 {
                            reverted.push(registered.id);
                        }
                    }
                    Err(error) => {
                        tracing::warn!(target: LOG_TARGET, service_key = %effect.service_key, error = ?error, "session_history_rollback_failed");
                        report.skipped += 1;
                    }
                }
            }
            // 只移除本次确认回退成功的记录；失败、跳过或执行期间新登记的记录保留。
            if !reverted.is_empty() {
                let mut effects = Self::locked(&self.effects)?;
                if let Some(list) = effects.get_mut(session_id) {
                    list.retain(|registered| !reverted.contains(&registered.id));
                }
            }
            let checkpoint = Self::locked(&self.checkpoints)?
                .get(session_id)
                .and_then(|checkpoints| checkpoints.last().cloned());
            if let Some(checkpoint) = checkpoint {
                report.checkpoint_reason = Some(checkpoint.reason);
                report.checkpoint_step_id = checkpoint.step_id;
            }
            Ok(report)
        })
    }

    fn record_checkpoint<'a>(
        &'a self,
        session_id: &'a SessionId,
        message_id: MessageId,
        reason: &'a str,
        label: Option<&'a str>,
        cut_message_id: Option<MessageId>,
        step_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), HistoryError>> {
        Box::pin(async move {
            let ctx = CheckpointCtx {
                message_id,
                reason: reason.to_string(),
                label: label.map(str::to_string),
                cut_message_id,
                step_id: step_id.map(str::to_string),
            };
            Self::locked(&self.checkpoints)?
                .entry(session_id.clone())
                .or_default()
                .push(ctx.clone());
            // 单个备份服务的检查点失败只告警，不中断本次登记。
            let services: Vec<Arc<dyn BackupService>> =
                Self::locked(&self.services)?.values().cloned().collect();
            for service in services {
                if let Err(error) = service.checkpoint(session_id, &ctx) {
                    tracing::warn!(target: LOG_TARGET, service_key = %service.service_key(), error = ?error, "session_history_checkpoint_failed");
                }
            }
            Ok(())
        })
    }
}

fn merge_diff_stats(base: Option<DiffStats>, incoming: Option<DiffStats>) -> Option<DiffStats> {
    match (base, incoming) {
        (None, None) => None,
        (Some(only), None) | (None, Some(only)) => Some(only),
        (Some(mut base), Some(incoming)) => {
            for path in incoming.files_changed {
                if !base.files_changed.contains(&path) {
                    base.files_changed.push(path);
                }
            }
            base.insertions += incoming.insertions;
            base.deletions += incoming.deletions;
            Some(base)
        }
    }
}
