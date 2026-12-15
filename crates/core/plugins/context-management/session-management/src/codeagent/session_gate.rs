//! 活跃会话操作门闩：`create`/`open` 登记代次，`close` 拒发新许可并等待在途操作归还。
//!
//! 门闩只登记"当前活跃"的会话，不保存关闭历史：关闭流程把会话置为 `Closing` 后不再发许可，
//! 排空在途操作即删除条目。这样"关闭后的写入"能拿到明确依据（拒绝），又不需要永久墓碑。
//!
//! 许可（[`Permit`]）是 RAII 守卫：提前返回、任务取消或 panic 展开都会归还计数；许可携带代次，
//! 旧代次的迟到归还不影响同 ID 的新代次。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use core_contracts::SessionId;
use tokio::sync::Notify;

/// 进程级活跃会话登记与许可发放。
pub(crate) struct ActiveSessions {
    entries: Mutex<HashMap<SessionId, GateEntry>>,
    /// 进程级代次分配器：条目被回收后也不复用旧代次，避免旧许可误伤新会话。
    next_generation: AtomicU64,
}

/// 一个会话的门闩状态。
struct GateEntry {
    /// 当前活跃代次：同 ID 每重新打开一次加一。
    generation: u64,
    /// 已进入关闭流程：拒绝新许可，只允许在途许可归还。
    closing: bool,
    /// 已发出、尚未归还的许可数。
    permits: u32,
    /// 本代次的归还通知；不同会话不会互相唤醒。
    returned: Arc<Notify>,
}

/// 一次元数据操作的许可；Drop 时归还。
pub(crate) struct Permit {
    gate: Arc<ActiveSessions>,
    session_id: SessionId,
    generation: u64,
}

impl ActiveSessions {
    /// 建一个空门闩。
    pub(crate) fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            next_generation: AtomicU64::new(1),
        }
    }

    /// 登记一次新的活跃代次（create/open）：同 ID 重新打开得到一个更新的代次。
    pub(crate) fn open(&self, session_id: &SessionId) -> u64 {
        let mut entries = self.entries();
        let generation = self.next_generation.fetch_add(1, Ordering::Relaxed);
        let returned = entries
            .entry(session_id.clone())
            .and_modify(|entry| {
                entry.generation = generation;
                entry.closing = false;
                entry.permits = 0;
            })
            .or_insert(GateEntry {
                generation,
                closing: false,
                permits: 0,
                returned: Arc::new(Notify::new()),
            })
            .returned
            .clone();
        drop(entries);
        // 唤醒上一代次的排空等待者，让它们按代次不匹配立即返回。
        returned.notify_waiters();
        generation
    }

    /// 申请一次操作许可；会话未登记或正在/已经关闭时返回 `None`。
    pub(crate) fn try_permit(self: &Arc<Self>, session_id: &SessionId) -> Option<Permit> {
        let mut entries = self.entries();
        let entry = entries.get_mut(session_id)?;
        if entry.closing {
            return None;
        }
        entry.permits = entry.permits.saturating_add(1);
        Some(Permit {
            gate: Arc::clone(self),
            session_id: session_id.clone(),
            generation: entry.generation,
        })
    }

    /// 置为关闭中并返回本次代次；未登记返回 `None`。重复调用返回同一代次（取消后重试）。
    pub(crate) fn begin_closing(&self, session_id: &SessionId) -> Option<u64> {
        let mut entries = self.entries();
        let entry = entries.get_mut(session_id)?;
        entry.closing = true;
        Some(entry.generation)
    }

    /// 会话当前是否活跃（已登记且未进入关闭流程）。
    pub(crate) fn is_active(&self, session_id: &SessionId) -> bool {
        self.entries()
            .get(session_id)
            .is_some_and(|entry| !entry.closing)
    }

    /// 会话是否有门闩条目（含正在关闭的）：没有条目的会话未在本进程打开。
    pub(crate) fn is_registered(&self, session_id: &SessionId) -> bool {
        self.entries().contains_key(session_id)
    }

    /// 会话当前代次；未登记返回 `None`。
    pub(crate) fn generation(&self, session_id: &SessionId) -> Option<u64> {
        self.entries().get(session_id).map(|entry| entry.generation)
    }

    /// 会话尚未归还的许可数（测试与诊断）。
    #[cfg(test)]
    pub(crate) fn outstanding(&self, session_id: &SessionId) -> u32 {
        self.entries()
            .get(session_id)
            .map_or(0, |entry| entry.permits)
    }

    /// 等待指定代次的在途许可全部归还；条目已被替换或删除时立即返回。
    pub(crate) async fn drain(&self, session_id: &SessionId, generation: u64) {
        loop {
            let returned = {
                let entries = self.entries();
                match entries.get(session_id) {
                    Some(entry) if entry.generation == generation && entry.permits > 0 => {
                        Arc::clone(&entry.returned)
                    }
                    _ => return,
                }
            };
            // 先注册等待再复查，避免归还发生在检查与 await 之间而丢唤醒。
            let notified = returned.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let still_waiting = {
                let entries = self.entries();
                match entries.get(session_id) {
                    Some(entry) if entry.generation == generation && entry.permits > 0 => true,
                    _ => false,
                }
            };
            if !still_waiting {
                return;
            }
            notified.await;
        }
    }

    /// 关闭完成后删除条目；代次不匹配（会话已被重新打开）时不动。
    pub(crate) fn release(&self, session_id: &SessionId, generation: u64) {
        let (removed, returned) = {
            let mut entries = self.entries();
            match entries.get(session_id) {
                Some(entry) if entry.generation == generation => {
                    let entry = entries.remove(session_id);
                    (true, entry.map(|entry| entry.returned))
                }
                _ => (false, None),
            }
        };
        if removed && let Some(returned) = returned {
            returned.notify_waiters();
        }
    }

    /// 归还一次许可；代次不匹配时忽略（旧代次的迟到归还）。
    fn end_permit(&self, session_id: &SessionId, generation: u64) {
        let mut entries = self.entries();
        let Some(entry) = entries.get_mut(session_id) else {
            return;
        };
        if entry.generation != generation {
            return;
        }
        entry.permits = entry.permits.saturating_sub(1);
        let returned = Arc::clone(&entry.returned);
        drop(entries);
        // 广播给同一会话的所有等待者；它们会按代次与许可数重新判定。
        returned.notify_waiters();
    }

    /// 登记表的标准锁；中毒时取回内部数据（登记表不承载业务状态，恢复比失败更安全）。
    fn entries(&self) -> MutexGuard<'_, HashMap<SessionId, GateEntry>> {
        match self.entries.lock() {
            Ok(entries) => entries,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

impl Permit {
    /// 本次许可所属的代次。
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        self.gate.end_permit(&self.session_id, self.generation);
    }
}

/// 只协调同一个会话的打开和自动清理。自动清理不等待正在打开的会话。
#[derive(Clone, Default)]
pub(crate) struct ArchiveGate(Arc<Mutex<HashMap<SessionId, usize>>>);

pub(crate) struct ArchiveGuard(ArchiveGate, SessionId);

impl ArchiveGate {
    pub(crate) fn opening(
        &self,
        id: &SessionId,
    ) -> Result<ArchiveGuard, context_management_contracts::session::SessionError> {
        let mut entries = self.0.lock().unwrap_or_else(|e| e.into_inner());
        // 零表示清理独占，正数是正在恢复或登记的调用数。
        if entries.get(id) == Some(&0) {
            return Err(context_management_contracts::session::SessionError::NotFound);
        }
        *entries.entry(id.clone()).or_insert(0) += 1;
        Ok(ArchiveGuard(self.clone(), id.clone()))
    }

    pub(crate) fn cleaning(&self, id: &SessionId) -> Option<ArchiveGuard> {
        let mut entries = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if entries.contains_key(id) {
            return None;
        }
        entries.insert(id.clone(), 0);
        Some(ArchiveGuard(self.clone(), id.clone()))
    }
}

impl Drop for ArchiveGuard {
    fn drop(&mut self) {
        let mut entries = (self.0).0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = entries.get_mut(&self.1) {
            if *count > 1 {
                *count -= 1;
            } else {
                entries.remove(&self.1);
            }
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/codeagent/session_gate/tests.rs"]
mod tests;
