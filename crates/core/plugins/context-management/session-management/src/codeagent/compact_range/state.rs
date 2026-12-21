//! 区间压缩的 per-session 消息引用状态：`msg-N` ↔ 会话消息标识。
//!
//! 标签只存在于内存：首次组装请求时按消息出现顺序分配，会话回退 / 重载时按当前消息顺序补齐，
//! 会话关闭时整体移除。映射不落盘——模型每次看到的标签都由当前消息视图重新派生，因此不需要
//! 在转录里迁移历史标签。
//!
//! 关闭与重建/分配共用同一把锁：会话关闭后，关闭前取得的旧请求不能再把引用表写回来。

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard};

use context_management_contracts::session::{Message, MessageBlock, MessageExt, MessageId};
use core_contracts::SessionId;

/// 单会话的引用映射。
#[derive(Debug, Default)]
struct MessageRefs {
    /// `msg-N` → 消息标识。
    by_ref: HashMap<String, MessageId>,
    /// 消息标识 → `msg-N`。
    by_raw: HashMap<MessageId, String>,
    /// 下一个标签序号。
    next: u32,
}

impl MessageRefs {
    /// 为消息标识分配标签；已分配过的消息复用同一标签。
    fn assign(&mut self, raw: &MessageId) -> String {
        if let Some(label) = self.by_raw.get(raw) {
            return label.clone();
        }
        self.next = self.next.saturating_add(1);
        let label = format!("msg-{}", self.next);
        self.by_ref.insert(label.clone(), raw.clone());
        self.by_raw.insert(raw.clone(), label.clone());
        label
    }

    /// 标签 → 消息标识。
    fn resolve(&self, label: &str) -> Option<MessageId> {
        self.by_ref.get(label).cloned()
    }
}

/// 全进程按会话隔离的引用状态。
#[derive(Default)]
pub(crate) struct RangeState {
    inner: Mutex<State>,
}

#[derive(Default)]
struct State {
    sessions: HashMap<SessionId, MessageRefs>,
    /// 已关闭、尚未重建的会话：关闭前取得的旧请求不得再写回引用表。
    closed: HashSet<SessionId>,
}

impl RangeState {
    /// 分配（或复用）消息标签；消息标识为空或会话已关闭时返回 `None`。
    pub(crate) fn assign(&self, session_id: &SessionId, raw: &MessageId) -> Option<String> {
        if raw.0.is_empty() {
            return None;
        }
        let mut state = self.state();
        if state.closed.contains(session_id) {
            return None;
        }
        Some(
            state
                .sessions
                .entry(session_id.clone())
                .or_default()
                .assign(raw),
        )
    }

    /// 标签 → 消息标识。
    pub(crate) fn resolve(&self, session_id: &SessionId, label: &str) -> Option<MessageId> {
        self.state()
            .sessions
            .get(session_id)
            .and_then(|refs| refs.resolve(label))
    }

    /// 会话重载 / 回退后按当前消息顺序补齐映射：已有标签保持不变，新消息继续编号。
    ///
    /// 重建会解除关闭标记：会话重新可用后，新的请求可以继续分配标签。
    pub(crate) fn rebuild(&self, session_id: &SessionId, messages: &[Message]) {
        let mut state = self.state();
        state.closed.remove(session_id);
        let refs = state.sessions.entry(session_id.clone()).or_default();
        for message in messages {
            // 与请求适配器共用同一套编号条件：user 总能注入；assistant 只在有正文块时注入。
            let labelable = match message {
                Message::User(_) => true,
                Message::Assistant(body) => body
                    .content
                    .iter()
                    .any(|block| matches!(block, MessageBlock::Text { .. })),
                _ => false,
            };
            if !labelable {
                continue;
            }
            let raw = &message.head().id;
            if !raw.0.is_empty() {
                refs.assign(raw);
            }
        }
    }

    /// 会话关闭后移除状态并标记关闭，不在进程里残留、也不接受旧请求写回。
    pub(crate) fn remove(&self, session_id: &SessionId) {
        let mut state = self.state();
        state.sessions.remove(session_id);
        state.closed.insert(session_id.clone());
    }

    /// 会话删除后连同关闭墓碑一并移除；关闭事件只移除引用状态，墓碑保留到删除或重建。
    pub(crate) fn forget(&self, session_id: &SessionId) {
        let mut state = self.state();
        state.sessions.remove(session_id);
        state.closed.remove(session_id);
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/compact_range/state/tests.rs"]
mod tests;
