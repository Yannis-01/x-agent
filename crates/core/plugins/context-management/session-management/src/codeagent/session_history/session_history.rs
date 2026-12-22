//! `session-history` 业务实现：可逆变更的内存登记、按回退范围的合并查询、变更服务分发与检查点分发。
//!
//! 持久化归属：可逆变更的持久化由各变更服务自己持有（file-backup 把每条文件变更写入 SQLite，
//! 并经 `BackupService::effects_in_range` 提供范围查询），session-history 不再把 effects 写进
//! JSONL 转录，也不再在会话恢复时重建注册表：
//! - [`SessionHistoryApi::record_effect`] 只做进程内登记（同一 `message_id` 追加、不覆盖）；
//! - [`SessionHistoryApi::get_effects`] / [`SessionHistoryApi::revert_effects`] 把内存注册表与全部
//!   已注册服务的 `effects_in_range` 合并（按 `message_id` + `service_key` + `payload` 去重），
//!   因此进程重启后仍能回退服务侧持久化过的变更；
//! - 恢复会话不重建 effects 注册表，只在回退时查询。
//!
//! 全部失败路径都是 fail-soft：服务查询失败只记 warn 并跳过该服务；回退时单个服务失败只计入
//! `skipped`，不中断其余分发。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use context_management_contracts::BoxFuture;
use context_management_contracts::session::MessageId;
use context_management_contracts::session::file_backup::DiffStats;
use context_management_contracts::session::session_history::{
    BackupService, CheckpointCtx, EffectRange, EffectRollbackReport, HistoryError,
    ReversibleEffect, SessionHistoryApi,
};
use core_contracts::SessionId;

const LOG_TARGET: &str = "codeagent_session_history";

/// 可逆变更登记项：登记序号用于区分同一会话内的多次登记，也用于回退后按条移除。
#[derive(Clone)]
struct RegisteredEffect {
    id: u64,
    effect: ReversibleEffect,
}

/// 合并查询的候选变更：内存登记项带登记序号，服务侧记录没有内存序号。
struct SelectedEffect {
    id: Option<u64>,
    effect: ReversibleEffect,
}

/// 合并去重键：同一变更可能同时出现在内存注册表与所属服务的持久化记录里。
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct EffectIdentity {
    message_id: MessageId,
    service_key: String,
    payload: String,
}

impl EffectIdentity {
    fn of(effect: &ReversibleEffect) -> Self {
        Self {
            message_id: effect.message_id.clone(),
            service_key: effect.service_key.clone(),
            // `Value` 的 `Display` 就是紧凑 JSON 序列化，且不会失败；只用作去重键，不参与日志。
            payload: effect.payload.to_string(),
        }
    }
}

/// 可逆变更登记表：进程内保存各会话的变更、备份服务与检查点；变更的持久化归各变更服务。
///
/// 内存变更按登记顺序存放，[`EffectRange`] 的起止按该顺序中首尾命中 `from`、`to` 的变更截取；
/// 服务侧记录按服务键排序后补充，合并结果因此可复现。
#[derive(Clone, Default)]
pub struct SessionHistory {
    /// 进程级变更服务注册表：`service_key` 去重，后注册者覆盖先注册者。
    services: Arc<Mutex<HashMap<String, Arc<dyn BackupService>>>>,
    /// 会话级 effects 注册表，按登记顺序保存。
    effects: Arc<Mutex<HashMap<SessionId, Vec<RegisteredEffect>>>>,
    /// 单调递增的登记序号，用于回退后按条移除内存登记。
    next_effect_id: Arc<AtomicU64>,
    /// 会话级检查点历史；回退报告的 checkpoint 元信息取自最近一次登记。
    checkpoints: Arc<Mutex<HashMap<SessionId, Vec<CheckpointCtx>>>>,
}

impl SessionHistory {
    /// 构造空注册表：不依赖转录端口，持久化由各变更服务自行负责。
    pub fn new() -> Self {
        Self {
            services: Arc::new(Mutex::new(HashMap::new())),
            effects: Arc::new(Mutex::new(HashMap::new())),
            next_effect_id: Arc::new(AtomicU64::new(0)),
            checkpoints: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// 会话关闭或删除：丢弃该会话的内存变更登记与检查点历史。
    pub fn forget_session(&self, session_id: &SessionId) {
        if let Ok(mut effects) = self.effects.lock() {
            effects.remove(session_id);
        }
        if let Ok(mut checkpoints) = self.checkpoints.lock() {
            checkpoints.remove(session_id);
        }
    }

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

    /// 内存注册表中 `[from, to]` 区间内的登记项，保持登记顺序。
    fn memory_range(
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

    /// 已注册服务的稳定快照：按服务键排序，保证合并结果里服务补充项的先后可复现。
    fn service_snapshot(&self) -> Result<Vec<(String, Arc<dyn BackupService>)>, HistoryError> {
        let services = Self::locked(&self.services)?;
        let mut snapshot: Vec<(String, Arc<dyn BackupService>)> = services
            .iter()
            .map(|(key, service)| (key.clone(), Arc::clone(service)))
            .collect();
        snapshot.sort_by(|left, right| left.0.cmp(&right.0));
        Ok(snapshot)
    }

    /// 合并内存注册表与各已注册服务的持久化记录（`message_id` + `service_key` + `payload` 去重）。
    ///
    /// 内存在前（保持登记顺序），服务按服务键顺序补充内存里没有的项；单服务查询失败只记 warn
    /// 并跳过该服务，不影响其余来源。
    fn collect_effects(
        &self,
        session_id: &SessionId,
        from: &MessageId,
        to: Option<&MessageId>,
    ) -> Result<Vec<SelectedEffect>, HistoryError> {
        let registered = self.memory_range(session_id, from, to)?;
        let mut seen: HashSet<EffectIdentity> = HashSet::with_capacity(registered.len());
        let mut selected: Vec<SelectedEffect> = Vec::with_capacity(registered.len());
        for entry in registered {
            seen.insert(EffectIdentity::of(&entry.effect));
            selected.push(SelectedEffect {
                id: Some(entry.id),
                effect: entry.effect,
            });
        }

        for (service_key, service) in self.service_snapshot()? {
            let effects = match service.effects_in_range(session_id, from, to) {
                Ok(effects) => effects,
                Err(error) => {
                    agent_telemetry::event!(
                        Warn,
                        "session_history_service_effects_query_failed",
                        session_id = session_id.as_str(),
                    );
                    tracing::warn!(
                        target: LOG_TARGET,
                        session_id = session_id.as_str(),
                        service_key = %service_key,
                        "error.type" = crate::diagnostics::history_error_type(&error),
                        "session_history_service_effects_query_failed"
                    );
                    continue;
                }
            };
            for effect in effects {
                if seen.insert(EffectIdentity::of(&effect)) {
                    selected.push(SelectedEffect { id: None, effect });
                }
            }
        }
        Ok(selected)
    }
}

impl SessionHistoryApi for SessionHistory {
    fn record_effect<'a>(
        &'a self,
        session_id: &'a SessionId,
        message_id: MessageId,
        effect: ReversibleEffect,
    ) -> BoxFuture<'a, Result<(), HistoryError>> {
        Box::pin(async move {
            // 一条变更只有一个锚点：以 `record_effect` 的 `message_id` 参数为准，避免 effect 内部
            // 字段与锚点不一致时范围查询互相矛盾。只做内存登记，持久化归 effect 所属服务。
            let mut effect = effect;
            effect.message_id = message_id;
            let id = self.next_effect_id.fetch_add(1, Ordering::Relaxed);
            Self::locked(&self.effects)?
                .entry(session_id.clone())
                .or_default()
                .push(RegisteredEffect { id, effect });
            Ok(())
        })
    }

    fn register_backup_service(&self, service: Box<dyn BackupService>) -> Result<(), HistoryError> {
        let key = service.service_key().to_string();
        let service: Arc<dyn BackupService> = Arc::from(service);
        let replaced = Self::locked(&self.services)?
            .insert(key.clone(), service)
            .is_some();
        if replaced {
            agent_telemetry::event!(Info, "session_history_backup_service_replaced");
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
            .collect_effects(session_id, &range.from, range.to.as_ref())?
            .into_iter()
            .map(|selected| selected.effect)
            .collect())
    }

    fn revert_effects<'a>(
        &'a self,
        session_id: &'a SessionId,
        from: MessageId,
        to: Option<MessageId>,
    ) -> BoxFuture<'a, Result<EffectRollbackReport, HistoryError>> {
        Box::pin(async move {
            let selected = self.collect_effects(session_id, &from, to.as_ref())?;
            let services: HashMap<String, Arc<dyn BackupService>> =
                Self::locked(&self.services)?.clone();
            let mut report = EffectRollbackReport::default();
            let mut reverted: Vec<u64> = Vec::new();
            // 后登记的变更先回退；单条失败只告警并计入 skipped，不中断其余回退。
            for selected in selected.iter().rev() {
                let effect = &selected.effect;
                let Some(service) = services.get(&effect.service_key) else {
                    agent_telemetry::event!(
                        Warn,
                        "session_history_service_unknown",
                        session_id = session_id.as_str(),
                    );
                    tracing::warn!(
                        target: LOG_TARGET,
                        session_id = session_id.as_str(),
                        service_key = %effect.service_key,
                        "session_history_service_unknown"
                    );
                    report.skipped += 1;
                    continue;
                };
                let service = Arc::clone(service);
                match service.rollback(session_id, effect) {
                    Ok(result) => {
                        report.rolled_back += result.rolled_back;
                        report.skipped += result.skipped;
                        report.diff_stats =
                            merge_diff_stats(report.diff_stats.take(), result.diff_stats);
                        let fully_reverted = result.rolled_back > 0 && result.skipped == 0;
                        if let (true, Some(id)) = (fully_reverted, selected.id) {
                            reverted.push(id);
                        }
                    }
                    Err(error) => {
                        agent_telemetry::event!(
                            Warn,
                            "session_history_rollback_failed",
                            session_id = session_id.as_str(),
                        );
                        tracing::warn!(
                            target: LOG_TARGET,
                            session_id = session_id.as_str(),
                            service_key = %effect.service_key,
                            "error.type" = crate::diagnostics::history_error_type(&error),
                            "session_history_rollback_failed"
                        );
                        report.skipped += 1;
                    }
                }
            }
            // 只移除本次确认回退成功的内存登记；失败、跳过或执行期间新登记的记录保留。
            // 服务侧记录由服务自己在 `rollback` 里标记 reverted，session-history 不再重复维护。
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
            // 单个备份服务的检查点失败只告警，不中断本次登记，也不吞掉其余服务的分发。
            for (service_key, service) in self.service_snapshot()? {
                if let Err(error) = service.checkpoint(session_id, &ctx) {
                    agent_telemetry::event!(
                        Warn,
                        "session_history_checkpoint_failed",
                        session_id = session_id.as_str(),
                    );
                    tracing::warn!(
                        target: LOG_TARGET,
                        session_id = session_id.as_str(),
                        service_key = %service_key,
                        "error.type" = crate::diagnostics::history_error_type(&error),
                        "session_history_checkpoint_failed"
                    );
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
