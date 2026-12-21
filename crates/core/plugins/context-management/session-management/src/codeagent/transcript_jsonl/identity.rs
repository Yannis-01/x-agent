//! transcript v2 写入侧的条目标识：分配 `uuid` / `timestamp`、按 uuid 拒绝重复、维护已落盘索引。
//!
//! v2 不再有父链字段：内容条目与操作条目都只带自己的 `uuid` 与 `timestamp`；顺序由文件顺序
//! （以及 op 的重放语义）决定。本模块只做纯 JSON 运算，不读写文件。

use context_management_contracts::transcript::transcript::{
    EntryRecord, EntryValue, Revision, TranscriptError, Uuid,
};
use serde_json::Value;

const EMPTY: Revision = Revision::MAX;
const DELETED: Revision = Revision::MAX - 1;

/// 写侧状态：已落盘 uuid 的 64 位指纹 → 首个修订号（紧凑开放寻址表，避免为每条历史消息保存完整 uuid 字符串）。
#[derive(Debug, Default, PartialEq, Eq)]
pub struct IdentityState {
    keys: Vec<u64>,
    revisions: Vec<Revision>,
    len: usize,
}

impl Clone for IdentityState {
    fn clone(&self) -> Self {
        Self {
            keys: self.keys.clone(),
            revisions: self.revisions.clone(),
            len: self.len,
        }
    }
}

pub(super) fn uuid_fingerprint(uuid: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for &byte in uuid.as_bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

impl IdentityState {
    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.len
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn get(&self, uuid: &str) -> Option<Revision> {
        if self.revisions.is_empty() {
            return None;
        }
        let mask = self.revisions.len() - 1;
        let mut slot = (uuid_fingerprint(uuid) as usize) & mask;
        loop {
            match self.revisions[slot] {
                EMPTY => return None,
                DELETED => {}
                revision if self.keys[slot] == uuid_fingerprint(uuid) => {
                    return Some(revision);
                }
                _ => {}
            }
            slot = (slot + 1) & mask;
        }
    }

    pub fn insert(&mut self, uuid: &str, revision: Revision) {
        if revision == EMPTY || revision == DELETED {
            return;
        }
        self.ensure_capacity(self.len + 1);
        self.insert_slot(uuid_fingerprint(uuid), revision);
    }

    pub fn insert_first(&mut self, uuid: &str, revision: Revision) {
        if self.get(uuid).is_none() {
            self.insert(uuid, revision);
        }
    }

    /// 合并另一份索引（已有条目保持首个胜出）。
    pub fn merge(&mut self, other: IdentityState) {
        for (key, revision) in other.keys.into_iter().zip(other.revisions) {
            if revision == EMPTY || revision == DELETED {
                continue;
            }
            if self.contains_key(key) {
                continue;
            }
            self.ensure_capacity(self.len + 1);
            self.insert_slot(key, revision);
        }
    }

    fn contains_key(&self, key: u64) -> bool {
        if self.revisions.is_empty() {
            return false;
        }
        let mask = self.revisions.len() - 1;
        let mut slot = (key as usize) & mask;
        loop {
            match self.revisions[slot] {
                EMPTY => return false,
                DELETED => {}
                _ if self.keys[slot] == key => return true,
                _ => {}
            }
            slot = (slot + 1) & mask;
        }
    }

    pub fn remove(&mut self, uuid: &str) {
        if self.revisions.is_empty() {
            return;
        }
        let fingerprint = uuid_fingerprint(uuid);
        let mask = self.revisions.len() - 1;
        let mut slot = (fingerprint as usize) & mask;
        loop {
            match self.revisions[slot] {
                EMPTY => return,
                revision if revision != DELETED && self.keys[slot] == fingerprint => {
                    self.revisions[slot] = DELETED;
                    self.len = self.len.saturating_sub(1);
                    return;
                }
                _ => {}
            }
            slot = (slot + 1) & mask;
        }
    }

    fn ensure_capacity(&mut self, needed: usize) {
        if self.revisions.is_empty() {
            self.rehash(1024);
            return;
        }
        // load 0.85 才扩容，1GiB 会话（约 3.4M 条）保持在 4M 槽位（约 64MiB）。
        if needed.saturating_mul(100) < self.revisions.len().saturating_mul(85) {
            return;
        }
        let capacity = (self.revisions.len() * 2).max(needed.next_power_of_two());
        self.rehash(capacity);
    }

    fn rehash(&mut self, capacity: usize) {
        let capacity = capacity.next_power_of_two().max(1024);
        let old_keys = std::mem::take(&mut self.keys);
        let old_revisions = std::mem::take(&mut self.revisions);
        self.keys = vec![0_u64; capacity];
        self.revisions = vec![EMPTY; capacity];
        self.len = 0;
        for (key, revision) in old_keys.into_iter().zip(old_revisions) {
            if revision != EMPTY && revision != DELETED {
                self.insert_slot(key, revision);
            }
        }
    }

    fn insert_slot(&mut self, key: u64, revision: Revision) {
        let mask = self.revisions.len() - 1;
        let mut slot = (key as usize) & mask;
        loop {
            match self.revisions[slot] {
                EMPTY => {
                    self.keys[slot] = key;
                    self.revisions[slot] = revision;
                    self.len += 1;
                    return;
                }
                DELETED => {
                    self.keys[slot] = key;
                    self.revisions[slot] = revision;
                    self.len += 1;
                    return;
                }
                existing if self.keys[slot] == key => {
                    // 同一指纹（同一 uuid 或极低概率 64 位碰撞）：首个胜出。
                    let _ = existing;
                    return;
                }
                _ => {}
            }
            slot = (slot + 1) & mask;
        }
    }
}

/// 赋值结果：uuid 已落盘 → 重复（携带原修订）；否则携带可直接编码的条目。
#[derive(Debug, Clone, PartialEq)]
pub enum IdentityOutcome {
    Duplicate(Revision),
    Write(EntryValue),
}

/// 为条目补全 `uuid` 与 `timestamp`。
///
/// - 非对象的条目返回 `BackendError`（`session_id` 为空）；
/// - `uuid` 不是非空字符串（缺失 / null / 空串 / 非字符串）→ 用 `new_uuid`；
/// - 补号后 `uuid ∈ recorded` → `Duplicate(原修订)`，不改状态；
/// - `timestamp` 不是非空字符串 → 用 `fallback_timestamp`；
/// - `recorded` 的登记由调用方在占号后完成。
pub fn assign_identity(
    state: &mut IdentityState,
    entry: EntryValue,
    new_uuid: Uuid,
    fallback_timestamp: &str,
) -> Result<IdentityOutcome, TranscriptError> {
    let Value::Object(mut fields) = entry else {
        return Err(TranscriptError::BackendError {
            session_id: String::new(),
            reason: "entry is not a JSON object".to_owned(),
        });
    };
    if !has_text(&fields, "uuid") {
        fields.insert("uuid".to_owned(), Value::String(new_uuid));
    }
    let uuid = fields["uuid"]
        .as_str()
        .expect("uuid was just ensured")
        .to_owned();
    if let Some(revision) = state.get(&uuid) {
        return Ok(IdentityOutcome::Duplicate(revision));
    }
    if !has_text(&fields, "timestamp") {
        fields.insert(
            "timestamp".to_owned(),
            Value::String(fallback_timestamp.to_owned()),
        );
    }
    Ok(IdentityOutcome::Write(Value::Object(fields)))
}

/// 由已落盘记录重建写侧状态：全部带 `uuid` 的条目 `uuid → revision`，文件序首个胜出。
#[allow(dead_code)]
pub fn identity_state_from_records(records: &[EntryRecord]) -> IdentityState {
    let mut state = IdentityState::default();
    for record in records {
        let Some(uuid) = record
            .entry
            .get("uuid")
            .and_then(Value::as_str)
            .filter(|uuid| !uuid.is_empty())
        else {
            continue;
        };
        state.insert_first(uuid, record.revision);
    }
    state
}

/// 字段是否为非空字符串；缺失、null、空串与其他类型都算「调用方没有提供可用值」。
fn has_text(fields: &serde_json::Map<String, Value>, key: &str) -> bool {
    fields
        .get(key)
        .and_then(Value::as_str)
        .is_some_and(|text| !text.is_empty())
}
