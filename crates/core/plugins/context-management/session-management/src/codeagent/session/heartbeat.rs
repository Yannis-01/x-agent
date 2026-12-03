//! `session` 插件的心跳保活与空闲回收（AR-SE-04/41~44）。
//!
//! 活动租约按来源分维度计数（工具执行 / 模型调用）：总数 0→1 时刷新会话的最近活动时刻，降至 0
//! 时同样刷新，空闲回收从这一刻重新起算。
//!
//! 空闲回收与 `dispose` 走**同一条收尾顺序**：先取会话写锁（等已在途的写入完成），再复核身份、
//! 租约与空闲条件，标记 `disposed`、落盘、从注册表移除，最后释放写锁并发布 `closed`。注册表锁
//! 只用于挑选候选与短暂复核，绝不跨 `await` 持有；因此一次扫描不会被在途写入抢跑，也不会把
//! 已落盘的消息留在视图之外。
//!
//! `SessionApi` 的实现块只有一处（`session.rs`），本模块只提供固有方法与注册表操作。

use std::sync::Arc;
use std::time::{Duration, Instant};

use context_management_contracts::session_management::session::SessionActivityReason;
use context_management_contracts::session_management::session::session::SessionClosedPayload;
use core_contracts::SessionId;
use tokio::sync::Mutex;

use super::Session;
use super::message_api::is_locked;

/// 日志 target。
const LOG_TARGET: &str = "codeagent_session";

impl Session {
    /// 记录一次活动开始：对应来源的租约 +1；总数 0→1 时刷新最近活动时刻。
    pub fn activity_started(&self, session_id: &SessionId, reason: SessionActivityReason) {
        self.adjust_leases(session_id, reason, LeaseDelta::Start);
    }

    /// 记录一次活动结束：对应来源的租约 -1（不低于 0）；总数降至 0 时刷新最近活动时刻，
    /// 空闲回收从此重新起算。
    pub fn activity_stopped(&self, session_id: &SessionId, reason: SessionActivityReason) {
        self.adjust_leases(session_id, reason, LeaseDelta::Stop);
    }

    /// 会话当前的租约总数；未登记的会话返回 `None`。
    pub fn lease_count(&self, session_id: &SessionId) -> Option<u32> {
        self.read_registry()
            .ok()?
            .get(session_id)
            .map(|entry| entry.leases.total())
    }

    pub async fn sweep_idle(&self, now: Instant) -> Vec<SessionId> {
        let idle_timeout = self.config().idle_timeout;
        let Some(candidates) = self.idle_candidates(now, idle_timeout) else {
            return Vec::new();
        };
        let mut reclaimed = Vec::new();
        for (session_id, write_lock) in candidates {
            if !self
                .reclaim_one(&session_id, write_lock, now, idle_timeout)
                .await
            {
                continue;
            }
            tracing::info!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                "session_idle_reclaimed"
            );
            reclaimed.push(session_id);
        }
        reclaimed
    }

    /// 收集空闲候选；注册表锁中毒时整轮跳过。
    fn idle_candidates(
        &self,
        now: Instant,
        idle_timeout: Duration,
    ) -> Option<Vec<(SessionId, Arc<Mutex<()>>)>> {
        let registry = match self.read_registry() {
            Ok(registry) => registry,
            Err(_) => {
                tracing::warn!(
                    target: LOG_TARGET,
                    "session_idle_sweep_registry_poisoned"
                );
                return None;
            }
        };
        Some(
            registry
                .ids()
                .into_iter()
                .filter(|session_id| {
                    registry.get(session_id).is_some_and(|entry| {
                        !entry.disposed
                            && entry.leases.total() == 0
                            && now.saturating_duration_since(entry.last_activity) >= idle_timeout
                    })
                })
                .filter_map(|session_id| {
                    registry
                        .get(&session_id)
                        .map(|entry| (session_id, entry.write_lock.clone()))
                })
                .collect(),
        )
    }

    /// 回收一个候选：写锁 → 标记 → flush → 排空门闩 → 移除 → 发 `closed`。
    ///
    /// 与会话写入共用一把写锁：在途写入要么已经完成（消息与视图都在），要么在拿到锁后看到
    /// 条目已销毁而干净失败；不会出现「已落盘但视图没有」的半途状态。
    async fn reclaim_one(
        &self,
        session_id: &SessionId,
        write_lock: Arc<Mutex<()>>,
        now: Instant,
        idle_timeout: Duration,
    ) -> bool {
        let serialized = write_lock.lock().await;
        let Some((disable_persistence, generation)) =
            self.mark_reclaimable(session_id, &write_lock, now, idle_timeout)
        else {
            drop(serialized);
            return false;
        };
        if !disable_persistence
            && let Err(error) = self.inner.transcript.api.flush(session_id).await
        {
            tracing::warn!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                error = ?error,
                "session_idle_flush_failed"
            );
        }
        // 与会话写锁解耦：排空元数据写入时不能持有它（hook 可能回调会话 API）。
        drop(serialized);
        if let Some(generation) = generation {
            self.inner
                .meta
                .lifecycle
                .finish_closing(session_id, generation)
                .await;
        }
        if !self.remove_reclaimed(session_id, &write_lock) {
            return false;
        }
        self.inner.events.closed(SessionClosedPayload {
            session_id: session_id.clone(),
        });
        true
    }

    /// 只移除仍是本次标记的那个条目；已被替换/移除时返回 `false`。
    fn remove_reclaimed(&self, session_id: &SessionId, write_lock: &Arc<Mutex<()>>) -> bool {
        let Ok(mut registry) = self.write_registry() else {
            tracing::warn!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                "session_idle_sweep_registry_poisoned"
            );
            return false;
        };
        let owns = registry
            .get(session_id)
            .is_some_and(|entry| is_locked(entry, write_lock));
        if owns {
            registry.remove(session_id);
        }
        owns
    }

    /// 在会话写锁已持有的前提下复核并标记可回收：身份未换、未销毁、无租约且仍空闲到期。
    /// 成功返回会话的持久化开关（`false` 表示仍需落盘）。
    fn mark_reclaimable(
        &self,
        session_id: &SessionId,
        write_lock: &Arc<Mutex<()>>,
        now: Instant,
        idle_timeout: std::time::Duration,
    ) -> Option<(bool, Option<u64>)> {
        let mut registry = self.write_registry().ok()?;
        let entry = registry.get_mut(session_id)?;
        if !is_locked(entry, write_lock)
            || entry.disposed
            || entry.leases.total() > 0
            || now.saturating_duration_since(entry.last_activity) < idle_timeout
        {
            return None;
        }
        entry.disposed = true;
        let generation = self.inner.meta.lifecycle.begin_closing(session_id);
        Some((entry.disable_persistence, generation))
    }

    /// 调整租约计数：`Start` 加一、`Stop` 减一（不低于 0）；只在总数 0↔1 的边界刷新最近活动
    /// 时刻。未登记的会话只记 warn，不凭空创建条目。
    fn adjust_leases(
        &self,
        session_id: &SessionId,
        reason: SessionActivityReason,
        delta: LeaseDelta,
    ) {
        let Ok(mut registry) = self.write_registry() else {
            tracing::warn!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                "session_activity_registry_poisoned"
            );
            return;
        };
        let Some(entry) = registry.get_mut(session_id) else {
            tracing::warn!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                "session_activity_for_unknown_session"
            );
            return;
        };
        // 已进入销毁流程的会话不再接受新租约：`close_session` 的「租约为零」检查与 disposed
        // 标记在同一临界区，拒绝新租约才能保证检查通过后不会被抢跑。结束租约仍然生效。
        if entry.disposed && matches!(delta, LeaseDelta::Start) {
            tracing::warn!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                "session_activity_after_dispose"
            );
            return;
        }
        let before = entry.leases.total();
        let slot = match reason {
            SessionActivityReason::ToolExec => &mut entry.leases.tool_exec,
            SessionActivityReason::ApiCall => &mut entry.leases.api_call,
        };
        match delta {
            LeaseDelta::Start => *slot = slot.saturating_add(1),
            LeaseDelta::Stop => *slot = slot.saturating_sub(1),
        }
        let after = entry.leases.total();
        // 0→1 开始新一段活动；1→0 释放完毕，空闲计时从此刻起算。
        if (before == 0 && after > 0) || (before > 0 && after == 0) {
            entry.last_activity = Instant::now();
        }
    }
}

/// 租约计数的一次调整方向。
#[derive(Clone, Copy)]
enum LeaseDelta {
    Start,
    Stop,
}
