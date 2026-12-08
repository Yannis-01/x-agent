//! transcript v2 写入侧的条目标识：分配 `uuid` / `timestamp`、按 uuid 拒绝重复、维护已落盘索引。
//!
//! v2 不再有父链字段：内容条目与操作条目都只带自己的 `uuid` 与 `timestamp`；顺序由文件顺序
//! （以及 op 的重放语义）决定。本模块只做纯 JSON 运算，不读写文件。

use std::collections::HashMap;

use context_management_contracts::transcript::transcript::{
    EntryRecord, EntryValue, Revision, TranscriptError, Uuid,
};
use serde_json::Value;

/// 写侧状态：已落盘 uuid → 修订号（首个胜出）。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct IdentityState {
    pub recorded: HashMap<Uuid, Revision>,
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
    if let Some(&revision) = state.recorded.get(&uuid) {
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
        state
            .recorded
            .entry(uuid.to_owned())
            .or_insert(record.revision);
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

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/transcript_jsonl/identity/tests.rs"]
mod tests;
