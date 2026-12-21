//! 区间压缩的 per-session 消息引用状态：`msg-N` ↔ 消息标识。
//!
//! 标签只存在于内存：首次组装请求时按消息出现顺序分配，会话回退 / 重载时按当前消息顺序补齐，
//! 会话关闭时整体移除。映射不落盘——模型每次看到的标签都由当前消息视图重新派生，因此不需要
//! 在转录里迁移历史标签。
//!
//! 为控制大转录恢复时的内存，标签表只存消息标识的 64 位指纹（槽位元数据已有同一哈希），
//! 不保存完整消息标识字符串，也不维护反向标签数组；压缩工具一次扫描解析本次需要的标签，
//! 解析时在当前请求消息视图里按指纹定位并取真实标识。
//!
//! 关闭与重建/分配共用同一把锁：会话关闭后，关闭前取得的旧请求不能再把引用表写回来。

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard};

use context_management_contracts::session::{
    Message, MessageBlock, MessageExt, MessageId, SessionError,
};
use core_contracts::SessionId;

use crate::codeagent::session::message_store::hash_message_id;

/// `u64 指纹 -> 标签序号` 的紧凑开放寻址表（值 0 为空槽，标签从 1 开始）。
#[derive(Clone, Debug, Default)]
struct HashLabels {
    keys: Vec<u64>,
    labels: Vec<u32>,
    len: usize,
}

impl HashLabels {
    fn get(&self, key: u64) -> Option<u32> {
        if self.labels.is_empty() {
            return None;
        }
        let mask = self.labels.len() - 1;
        let mut slot = (key as usize) & mask;
        loop {
            let label = self.labels[slot];
            if label == 0 {
                return None;
            }
            if self.keys[slot] == key {
                return Some(label);
            }
            slot = (slot + 1) & mask;
        }
    }

    fn insert(&mut self, key: u64, label: u32) {
        self.ensure_capacity(self.len + 1);
        let mask = self.labels.len() - 1;
        let mut slot = (key as usize) & mask;
        loop {
            if self.labels[slot] == 0 {
                self.keys[slot] = key;
                self.labels[slot] = label;
                self.len += 1;
                return;
            }
            if self.keys[slot] == key {
                return;
            }
            slot = (slot + 1) & mask;
        }
    }

    fn ensure_capacity(&mut self, needed: usize) {
        if self.labels.is_empty() {
            self.rehash(1024);
            return;
        }
        if needed.saturating_mul(100) < self.labels.len().saturating_mul(85) {
            return;
        }
        let capacity = (self.labels.len() * 2).next_power_of_two();
        self.rehash(capacity);
    }

    fn rehash(&mut self, capacity: usize) {
        let capacity = capacity.next_power_of_two().max(1024);
        let old_keys = std::mem::take(&mut self.keys);
        let old_labels = std::mem::take(&mut self.labels);
        self.keys = vec![0_u64; capacity];
        self.labels = vec![0_u32; capacity];
        self.len = 0;
        for (key, label) in old_keys.into_iter().zip(old_labels) {
            if label != 0 {
                self.insert(key, label);
            }
        }
    }
}

/// 单会话的引用映射。
#[derive(Clone, Debug, Default)]
struct MessageRefs {
    /// 消息标识指纹 → 标签序号。
    by_raw: HashLabels,
    /// 下一个标签序号。
    next: u32,
}

impl MessageRefs {
    /// 为消息标识指纹分配标签序号；已分配过的复用同一序号。
    fn assign_label_hash(&mut self, hash: u64) -> u32 {
        if let Some(label) = self.by_raw.get(hash) {
            return label;
        }
        self.next = self.next.saturating_add(1);
        let label = self.next;
        self.by_raw.insert(hash, label);
        label
    }

    /// 为消息标识指纹分配标签；已分配过的复用同一标签。
    fn assign_hash(&mut self, hash: u64) -> String {
        format!("msg-{}", self.assign_label_hash(hash))
    }

    /// 为消息标识分配标签；已分配过的复用同一标签。
    fn assign(&mut self, raw: &MessageId) -> String {
        self.assign_hash(hash_message_id(&raw.0))
    }

    /// 标签 → 消息标识指纹（仅测试使用；生产按需批量解析标签）。
    #[cfg(test)]
    fn resolve_hash(&self, label: &str) -> Option<u64> {
        let number = parse_label(label)?;
        for (index, &label) in self.by_raw.labels.iter().enumerate() {
            if label == number {
                return Some(self.by_raw.keys[index]);
            }
        }
        None
    }
}

/// 全进程按会话隔离的引用状态。
#[derive(Default)]
pub(crate) struct RangeState {
    inner: Mutex<State>,
}

#[derive(Default)]
struct State {
    sessions: std::collections::HashMap<SessionId, MessageRefs>,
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

    /// 批量解析本次请求需要的 `msg-N` 标签；一次扫描指纹表，未命中的标签留给原始 id 匹配。
    pub(crate) fn resolve_labels(
        &self,
        session_id: &SessionId,
        labels: &[&str],
    ) -> HashMap<String, u64> {
        let state = self.state();
        let Some(refs) = state.sessions.get(session_id) else {
            return HashMap::new();
        };
        let mut wanted: HashSet<u32> = labels
            .iter()
            .filter_map(|label| parse_label(label))
            .collect();
        if wanted.is_empty() {
            return HashMap::new();
        }
        let mut by_number: HashMap<u32, u64> = HashMap::new();
        for (index, &label) in refs.by_raw.labels.iter().enumerate() {
            if label != 0 && wanted.remove(&label) {
                by_number.insert(label, refs.by_raw.keys[index]);
                if wanted.is_empty() {
                    break;
                }
            }
        }
        let mut resolved = HashMap::new();
        for &label in labels {
            if let Some(number) = parse_label(label)
                && let Some(&hash) = by_number.get(&number)
            {
                resolved.insert(label.to_owned(), hash);
            }
        }
        resolved
    }

    #[cfg(test)]
    pub(crate) fn resolve_hash(&self, session_id: &SessionId, label: &str) -> Option<u64> {
        self.state()
            .sessions
            .get(session_id)
            .and_then(|refs| refs.resolve_hash(label))
    }

    /// 会话重载 / 回退后按当前消息顺序补齐映射：已有标签保持不变，新消息继续编号。
    pub(crate) fn rebuild(&self, session_id: &SessionId, messages: &[Message]) {
        let hashes: Vec<u64> = messages.iter().filter_map(labelable_hash).collect();
        self.rebuild_hashes(session_id, &hashes);
    }

    /// 通过调用方提供的遍历闭包流式重建映射，避免在调用侧先收集一份中间 `Vec<u64>`。
    pub(crate) fn rebuild_with<F>(
        &self,
        session_id: &SessionId,
        mut visit: F,
    ) -> Result<(), SessionError>
    where
        F: FnMut(&mut dyn FnMut(u64)) -> Result<(), SessionError>,
    {
        let mut state = self.state();
        let mut refs = state.sessions.get(session_id).cloned().unwrap_or_default();
        visit(&mut |hash| {
            refs.assign_label_hash(hash);
        })?;
        state.closed.remove(session_id);
        state.sessions.insert(session_id.clone(), refs);
        Ok(())
    }

    /// 用当前视图槽位的 labelable 消息标识指纹重建映射，不物化也不加载消息正文。
    pub(crate) fn rebuild_hashes(&self, session_id: &SessionId, hashes: &[u64]) {
        let mut state = self.state();
        state.closed.remove(session_id);
        let refs = state.sessions.entry(session_id.clone()).or_default();
        for &hash in hashes {
            refs.assign_label_hash(hash);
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

fn parse_label(label: &str) -> Option<u32> {
    let digits = label.strip_prefix("msg-")?;
    if digits.is_empty()
        || digits.starts_with('0')
        || !digits.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    digits.parse::<u32>().ok()
}

fn labelable_hash(message: &Message) -> Option<u64> {
    let labelable = match message {
        Message::User(_) => true,
        Message::Assistant(body) => body
            .content
            .iter()
            .any(|block| matches!(block, MessageBlock::Text { .. })),
        _ => false,
    };
    let raw = &message.head().id;
    (labelable && !raw.0.is_empty()).then(|| hash_message_id(&raw.0))
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/compact_range/state/tests.rs"]
mod tests;
