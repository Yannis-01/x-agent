//! 槽位消息视图：视图与操作历史只保存槽位引用，消息正文由分页 `MessageStore` 唯一持有。

use std::path::PathBuf;
use std::sync::Arc;

use context_management_contracts::ORIGINAL_UUID_META;
use context_management_contracts::session::{
    Message, MessageBlock, MessageExt, MessageId, MessageRevision,
};

use super::message_store::{MessageStore, MessageStoreError, SlotId, SlotKind, SlotMeta};

/// 瞬态写入输入：消息对象只在本次写入计划/apply 期间存在，不进入历史或视图。
#[derive(Clone, Debug)]
pub(crate) enum Op {
    Append(Vec<Message>),
    Replace {
        start: usize,
        end: usize,
        with: Vec<Message>,
    },
    Insert {
        at: usize,
        messages: Vec<Message>,
    },
    Delete {
        start: usize,
        end: usize,
    },
    Rewind {
        keep: usize,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SlotRange {
    pub first: SlotId,
    pub count: u32,
}

impl SlotRange {
    pub(crate) fn new(first: SlotId, count: u32) -> Self {
        Self { first, count }
    }

    pub(crate) fn len(&self) -> usize {
        self.count as usize
    }

    pub(crate) fn slots(&self) -> impl Iterator<Item = SlotId> + '_ {
        let first = self.first;
        let end = first.saturating_add(self.count);
        first..end
    }
}

/// 落历史的槽位操作；只含槽位范围/下标，不含消息内容。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ViewOp {
    Append {
        slots: SlotRange,
    },
    Replace {
        start: usize,
        end: usize,
        with: SlotRange,
    },
    Insert {
        at: usize,
        slots: SlotRange,
    },
    Delete {
        start: usize,
        end: usize,
    },
    Rewind {
        keep: usize,
    },
}

/// 紧凑操作日志：每条 op 编码为 tag + 若干 u32，append 仅 9 字节。
#[derive(Default)]
struct OpLog {
    bytes: Vec<u8>,
}

impl OpLog {
    fn push(&mut self, op: &ViewOp) {
        match op {
            ViewOp::Append { slots } => {
                self.bytes.push(0);
                push_u32(&mut self.bytes, slots.first);
                push_u32(&mut self.bytes, slots.count);
            }
            ViewOp::Replace { start, end, with } => {
                self.bytes.push(1);
                push_u32(&mut self.bytes, *start as u32);
                push_u32(&mut self.bytes, *end as u32);
                push_u32(&mut self.bytes, with.first);
                push_u32(&mut self.bytes, with.count);
            }
            ViewOp::Insert { at, slots } => {
                self.bytes.push(2);
                push_u32(&mut self.bytes, *at as u32);
                push_u32(&mut self.bytes, slots.first);
                push_u32(&mut self.bytes, slots.count);
            }
            ViewOp::Delete { start, end } => {
                self.bytes.push(3);
                push_u32(&mut self.bytes, *start as u32);
                push_u32(&mut self.bytes, *end as u32);
            }
            ViewOp::Rewind { keep } => {
                self.bytes.push(4);
                push_u32(&mut self.bytes, *keep as u32);
            }
        }
    }

    fn iter(&self) -> OpIter<'_> {
        OpIter {
            bytes: &self.bytes,
            position: 0,
        }
    }
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

struct OpIter<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl Iterator for OpIter<'_> {
    type Item = ViewOp;

    fn next(&mut self) -> Option<Self::Item> {
        let tag = *self.bytes.get(self.position)?;
        self.position += 1;
        let read = |offset: usize| -> Option<u32> {
            let start = self.position + offset * 4;
            let slice = self.bytes.get(start..start + 4)?;
            Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
        };
        let op = match tag {
            0 => {
                let first = read(0)?;
                let count = read(1)?;
                self.position += 8;
                ViewOp::Append {
                    slots: SlotRange::new(first, count),
                }
            }
            1 => {
                let start = read(0)? as usize;
                let end = read(1)? as usize;
                let first = read(2)?;
                let count = read(3)?;
                self.position += 16;
                ViewOp::Replace {
                    start,
                    end,
                    with: SlotRange::new(first, count),
                }
            }
            2 => {
                let at = read(0)? as usize;
                let first = read(1)?;
                let count = read(2)?;
                self.position += 12;
                ViewOp::Insert {
                    at,
                    slots: SlotRange::new(first, count),
                }
            }
            3 => {
                let start = read(0)? as usize;
                let end = read(1)? as usize;
                self.position += 8;
                ViewOp::Delete { start, end }
            }
            4 => {
                let keep = read(0)? as usize;
                self.position += 4;
                ViewOp::Rewind { keep }
            }
            _ => return None,
        };
        Some(op)
    }
}

pub(crate) struct ViewLog {
    store: Arc<MessageStore>,
    view: Vec<SlotId>,
    /// 冷启动恢复得到的基线视图（revision = base_revision 时的快照）；后续 ops 只记录增量。
    base: Option<Arc<[SlotId]>>,
    base_revision: u64,
    ops: OpLog,
    revision: u64,
}

impl ViewLog {
    pub(crate) fn new(swap_dir: PathBuf, ram_budget: usize) -> Self {
        Self::with_store(Arc::new(MessageStore::new(swap_dir, ram_budget)))
    }

    pub(crate) fn with_store(store: Arc<MessageStore>) -> Self {
        Self {
            store,
            view: Vec::new(),
            base: None,
            base_revision: 0,
            ops: OpLog::default(),
            revision: 0,
        }
    }

    /// 冷启动恢复得到的最终视图：视图槽位进入 live，并为每个槽位记录一次 append 修订，
    /// 保持旧 MessageLog 恢复后 revision = 视图消息数的语义。
    pub(crate) fn restored(store: Arc<MessageStore>, view_slots: Vec<SlotId>) -> Self {
        let mut log = Self::with_store(store);
        if let Err(error) = log.store.set_slots_live(&view_slots, true) {
            tracing::warn!(
                target: "codeagent_session",
                error = %error,
                "message_view_restore_mark_live_failed"
            );
        }
        let base_len = view_slots.len() as u64;
        log.view = view_slots;
        log.base = None;
        log.base_revision = base_len;
        log.revision = base_len;
        log
    }

    /// 冷启动重放临时日志专用：追加消息但不记操作历史/修订（最终由 finish_restored 生成基线）。
    pub(crate) fn replay_append(&mut self, message: Message) -> Result<(), MessageStoreError> {
        let slot = self.store.insert_live(&message, SlotKind::Transcript)?;
        self.view.push(slot);
        Ok(())
    }

    /// 把临时重放视图固化为冷启动基线视图：附上前缀（pinned）与尾部（metadata）槽位。
    pub(crate) fn finish_restored(
        mut self,
        prefix_slots: Vec<SlotId>,
        trailing_slots: Vec<SlotId>,
    ) -> Self {
        if let Err(error) = self.store.set_slots_live(&prefix_slots, true) {
            tracing::warn!(
                target: "codeagent_session",
                error = %error,
                "message_view_restore_prefix_live_failed"
            );
        }
        if let Err(error) = self.store.set_slots_live(&trailing_slots, true) {
            tracing::warn!(
                target: "codeagent_session",
                error = %error,
                "message_view_restore_trailing_live_failed"
            );
        }
        let mut view = prefix_slots;
        view.extend(self.view.drain(..));
        view.extend(trailing_slots);
        let base_len = view.len() as u64;
        self.view = view;
        self.base = None;
        self.base_revision = base_len;
        self.ops = OpLog::default();
        self.revision = base_len;
        self
    }

    /// 冷启动重放中按下标替换视图槽位，并更新 live 状态。
    pub(crate) fn replace_replay_slot_at(
        &mut self,
        index: usize,
        new: SlotId,
    ) -> Result<(), MessageStoreError> {
        if let Some(old) = self.view.get(index).copied() {
            self.view[index] = new;
            self.store.set_slots_live(&[new], true)?;
            self.store.set_slots_live(&[old], false)?;
        }
        Ok(())
    }

    /// 冷启动重放中替换一个视图槽位（老转录空 id 补号），并更新 live 状态。
    pub(crate) fn replace_replay_slot(
        &mut self,
        old: SlotId,
        new: SlotId,
    ) -> Result<(), MessageStoreError> {
        if let Some(position) = self.view.iter().position(|slot| *slot == old) {
            self.view[position] = new;
            self.store.set_slot_live(new, true)?;
            self.store.set_slot_live(old, false)?;
        }
        Ok(())
    }

    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    pub(crate) fn view_slots(&self) -> &[SlotId] {
        &self.view
    }

    pub(crate) fn len(&self) -> usize {
        self.view.len()
    }

    pub(crate) fn store(&self) -> Arc<MessageStore> {
        Arc::clone(&self.store)
    }

    pub(crate) fn slot(&self, slot: SlotId) -> Option<SlotMeta> {
        self.store.slot_meta(slot)
    }

    /// 应用一次写入/编辑并返回新修订号；消息内容只在此刻编码进分页存储，随后从调用方释放。
    pub(crate) fn apply(&mut self, op: Op) -> Result<u64, MessageStoreError> {
        // 仅在写入会改动基线前缀时冻结一份基线快照；常见的尾部追加/基线之后编辑不复制。
        let base_len = self.base_revision as usize;
        let may_touch_base = match &op {
            Op::Append(_) => false,
            Op::Replace { start, .. } => *start < base_len,
            Op::Insert { at, .. } => *at < base_len,
            Op::Delete { start, .. } => *start < base_len,
            Op::Rewind { keep } => *keep < base_len,
        };
        if may_touch_base && self.base.is_none() && base_len > 0 {
            self.base = Some(self.view[..base_len].into());
        }
        let view_op = match op {
            Op::Append(messages) => {
                let slots = self.insert_range(&messages, SlotKind::Transcript)?;
                for slot in slots.slots() {
                    self.store.set_slot_live(slot, true)?;
                }
                self.view.extend(slots.slots());
                ViewOp::Append { slots }
            }
            Op::Replace { start, end, with } => {
                if start > end || end >= self.view.len() {
                    return Err(MessageStoreError::Codec(
                        "replace range out of view".to_owned(),
                    ));
                }
                let slots = self.insert_range(&with, SlotKind::Inline)?;
                for slot in slots.slots() {
                    self.store.set_slot_live(slot, true)?;
                }
                let removed: Vec<SlotId> = self.view.drain(start..=end).collect();
                for slot in removed {
                    self.store.set_slot_live(slot, false)?;
                }
                self.view.splice(start..start, slots.slots());
                ViewOp::Replace {
                    start,
                    end,
                    with: slots,
                }
            }
            Op::Insert { at, messages } => {
                if at > self.view.len() {
                    return Err(MessageStoreError::Codec(
                        "insert position out of view".to_owned(),
                    ));
                }
                let slots = self.insert_range(&messages, SlotKind::Inline)?;
                for slot in slots.slots() {
                    self.store.set_slot_live(slot, true)?;
                }
                self.view.splice(at..at, slots.slots());
                ViewOp::Insert { at, slots }
            }
            Op::Delete { start, end } => {
                if start > end || end >= self.view.len() {
                    return Err(MessageStoreError::Codec(
                        "delete range out of view".to_owned(),
                    ));
                }
                let removed: Vec<SlotId> = self.view.drain(start..=end).collect();
                for slot in removed {
                    self.store.set_slot_live(slot, false)?;
                }
                ViewOp::Delete { start, end }
            }
            Op::Rewind { keep } => {
                let keep = keep.min(self.view.len());
                let removed: Vec<SlotId> = self.view.drain(keep..).collect();
                for slot in removed {
                    self.store.set_slot_live(slot, false)?;
                }
                ViewOp::Rewind { keep }
            }
        };
        self.ops.push(&view_op);
        self.revision += 1;
        Ok(self.revision)
    }

    fn insert_range(
        &self,
        messages: &[Message],
        kind: SlotKind,
    ) -> Result<SlotRange, MessageStoreError> {
        let first = u32::try_from(self.store.slot_count())
            .map_err(|_| MessageStoreError::Codec("slot id overflow".to_owned()))?;
        for message in messages {
            self.store.insert(message, kind)?;
        }
        let count = u32::try_from(messages.len())
            .map_err(|_| MessageStoreError::Codec("message count overflow".to_owned()))?;
        Ok(SlotRange::new(first, count))
    }

    pub(crate) fn materialize(&self) -> Result<Vec<Message>, MessageStoreError> {
        self.store.load_many(&self.view)
    }

    pub(crate) fn view_slots_at(&self, revision: u64) -> Option<Vec<SlotId>> {
        if revision > self.revision {
            return None;
        }
        if revision <= self.base_revision {
            if let Some(base) = &self.base {
                return Some(base[..revision as usize].to_vec());
            }
            return Some(self.view[..revision as usize].to_vec());
        }
        let mut view = match &self.base {
            Some(base) => base.to_vec(),
            None => self.view[..self.base_revision as usize].to_vec(),
        };
        let count = (revision - self.base_revision) as usize;
        for op in self.ops.iter().take(count) {
            apply_view_op(&mut view, &op, &self.store)?;
        }
        Some(view)
    }

    pub(crate) fn materialize_at(
        &self,
        revision: u64,
    ) -> Result<Option<Vec<Message>>, MessageStoreError> {
        let Some(slots) = self.view_slots_at(revision) else {
            return Ok(None);
        };
        self.store.load_many(&slots).map(Some)
    }

    pub(crate) fn message_at(&self, index: usize) -> Result<Message, MessageStoreError> {
        let slot = *self
            .view
            .get(index)
            .ok_or_else(|| MessageStoreError::Codec("view index out of range".to_owned()))?;
        self.store.load(slot)
    }

    pub(crate) fn messages_in_range(
        &self,
        start: usize,
        end: usize,
    ) -> Result<Vec<Message>, MessageStoreError> {
        if start > end || end >= self.view.len() {
            return Err(MessageStoreError::Codec(
                "view range out of bounds".to_owned(),
            ));
        }
        self.store.load_many(&self.view[start..=end])
    }

    pub(crate) fn position(&self, id: &MessageId) -> Result<Option<usize>, MessageStoreError> {
        let target = MessageStore::hash_message_id(&id.0);
        for (index, &slot) in self.view.iter().enumerate() {
            let Some(meta) = self.store.slot_meta(slot) else {
                continue;
            };
            if meta.message_id_hash != target {
                continue;
            }
            let message = self.store.load(slot)?;
            if &message.head().id == id {
                return Ok(Some(index));
            }
        }
        Ok(None)
    }

    pub(crate) fn last_position(&self, id: &MessageId) -> Result<Option<usize>, MessageStoreError> {
        let target = MessageStore::hash_message_id(&id.0);
        for (index, &slot) in self.view.iter().enumerate().rev() {
            let Some(meta) = self.store.slot_meta(slot) else {
                continue;
            };
            if meta.message_id_hash != target {
                continue;
            }
            let message = self.store.load(slot)?;
            if &message.head().id == id {
                return Ok(Some(index));
            }
        }
        Ok(None)
    }

    /// 按转录 uuid 在当前视图定位（锚点重放使用）；哈希命中后加载消息精确校验。
    pub(crate) fn uuid_position(&self, uuid: &str) -> Result<Option<usize>, MessageStoreError> {
        let target = MessageStore::hash_uuid(uuid);
        for (index, &slot) in self.view.iter().enumerate() {
            let Some(meta) = self.store.slot_meta(slot) else {
                continue;
            };
            if meta.uuid_hash != target {
                continue;
            }
            let message = self.store.load(slot)?;
            if message.head().uuid == uuid {
                return Ok(Some(index));
            }
        }
        Ok(None)
    }

    pub(crate) fn persisted_bounds(
        &self,
        start: usize,
        end: usize,
    ) -> Result<Option<(String, String)>, MessageStoreError> {
        if start > end || end >= self.view.len() {
            return Ok(None);
        }
        let Some(from_slot) = self.find_persisted_slot(start, end + 1) else {
            return Ok(None);
        };
        let Some(to_slot) = self.find_persisted_slot_rev(start, end + 1) else {
            return Ok(None);
        };
        let from = self.store.load(from_slot)?;
        let to = self.store.load(to_slot)?;
        let (Some(from), Some(to)) = (anchor_uuid(&from), anchor_uuid(&to)) else {
            return Ok(None);
        };
        Ok(Some((from, to)))
    }

    pub(crate) fn next_persisted(&self, from: usize) -> Result<Option<String>, MessageStoreError> {
        if from >= self.view.len() {
            return Ok(None);
        }
        let Some(slot) = self.find_persisted_slot(from, self.view.len()) else {
            return Ok(None);
        };
        let message = self.store.load(slot)?;
        Ok(anchor_uuid(&message))
    }

    fn find_persisted_slot(&self, start: usize, end_exclusive: usize) -> Option<SlotId> {
        for index in start..end_exclusive {
            let slot = *self.view.get(index)?;
            let meta = self.store.slot_meta(slot)?;
            if meta.flags.is_persist() {
                return Some(slot);
            }
        }
        None
    }

    fn find_persisted_slot_rev(&self, start: usize, end_exclusive: usize) -> Option<SlotId> {
        let mut index = end_exclusive;
        while index > start {
            index -= 1;
            let slot = *self.view.get(index)?;
            if let Some(meta) = self.store.slot_meta(slot)
                && meta.flags.is_persist()
            {
                return Some(slot);
            }
        }
        None
    }

    /// 累加当前视图里 assistant 消息的 usage（无 assistant 槽位时不加载任何消息，避免整份物化）。
    pub(crate) fn usage_totals(&self) -> Result<Option<serde_json::Value>, MessageStoreError> {
        let assistant_slots: Vec<SlotId> = self
            .view
            .iter()
            .copied()
            .filter(|slot| {
                self.store
                    .slot_meta(*slot)
                    .is_some_and(|meta| meta.flags.is_assistant())
            })
            .collect();
        if assistant_slots.is_empty() {
            return Ok(None);
        }
        let mut input = 0_u64;
        let mut output = 0_u64;
        let mut cache_read = 0_u64;
        let mut cache_write = 0_u64;
        let mut seen = false;
        for slot in assistant_slots {
            let message = self.store.load(slot)?;
            let Message::Assistant(body) = message else {
                continue;
            };
            let Some(usage) = body.usage else {
                continue;
            };
            seen = true;
            input = input.saturating_add(usage.input_tokens);
            output = output.saturating_add(usage.output_tokens);
            cache_read = cache_read.saturating_add(usage.cache_read_input_tokens);
            cache_write = cache_write.saturating_add(usage.cache_creation_input_tokens);
        }
        Ok(seen.then(|| {
            serde_json::json!({
                "input": input,
                "output": output,
                "cache": { "read": cache_read, "write": cache_write },
            })
        }))
    }
}

fn apply_view_op(view: &mut Vec<SlotId>, op: &ViewOp, store: &MessageStore) -> Option<()> {
    match *op {
        ViewOp::Append { slots } => {
            if slots.count > 0 {
                let first = slots.first;
                let end = first.checked_add(slots.count)?;
                if (end as usize) > store.slot_count() {
                    return None;
                }
                view.extend(first..end);
            }
        }
        ViewOp::Replace { start, end, with } => {
            if start > end || end >= view.len() {
                return None;
            }
            let slots: Vec<SlotId> = with.slots().collect();
            view.splice(start..=end, slots);
        }
        ViewOp::Insert { at, slots } => {
            if at > view.len() {
                return None;
            }
            let slots: Vec<SlotId> = slots.slots().collect();
            view.splice(at..at, slots);
        }
        ViewOp::Delete { start, end } => {
            if start > end || end >= view.len() {
                return None;
            }
            view.drain(start..=end);
        }
        ViewOp::Rewind { keep } => view.truncate(keep),
    }
    Some(())
}

fn anchor_uuid(message: &Message) -> Option<String> {
    let head = message.head();
    if head.is_persist {
        return Some(head.uuid.clone());
    }
    head.meta
        .get(ORIGINAL_UUID_META)
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
}

pub fn revision_id(revision: u64) -> MessageRevision {
    MessageRevision {
        revision_id: revision.to_string(),
    }
}

pub fn revision_number(id: &MessageRevision) -> Option<u64> {
    id.revision_id.parse().ok()
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session/view_log/tests.rs"]
mod tests;
