//! 会话视图重放：把转录的原始条目（内容 + 操作）重放成当前消息视图。
//!
//! 转录层只负责事件的读取与记录；`op`（插入 / 删除 / 替换 / 回退 / 压缩）对视图的影响由
//! 会话层在这里按文件顺序重放。本模块只做纯 JSON 运算，不读写文件。
//!
//! 视图规则：
//! - 内容条目（`EntryType::TranscriptMessage`）按文件序追加到视图尾部；
//! - 元数据条目不进消息视图，但在输出中按文件序附在消息之后；
//! - op 条目按 `op.kind` 修改视图：`insert` / `delete` / `replace` / `rewind` / `compact`；
//! - 锚点/区间一律用条目 `uuid` 定位；定位失败时跳过该 op 并记诊断（视图保持 op 之前的状态）。

use context_management_contracts::transcript::transcript::{EntryRecord, EntryValue, Revision};
use serde_json::Value;
use std::collections::HashMap;

use crate::codeagent::transcript_jsonl::format::{RecordKind, entry_timestamp_millis, record_kind};

const LOG_TARGET: &str = "codeagent_session";

/// 磁盘上 op 条目的 `op.kind` 取值。
const KIND_INSERT: &str = "insert";
const KIND_DELETE: &str = "delete";
const KIND_REPLACE: &str = "replace";
const KIND_REWIND: &str = "rewind";
const KIND_COMPACT: &str = "compact";

const FIELD_UUID: &str = "uuid";
const FIELD_TYPE: &str = "type";
const FIELD_MESSAGE: &str = "message";
/// 附件和扩展条目的载荷字段：`type=attachment|extension` 的条目不带 `message` 信封。
const FIELD_OP: &str = "op";
const FIELD_KIND: &str = "kind";
const FIELD_FROM: &str = "from";
const FIELD_TO: &str = "to";
const FIELD_ANCHOR: &str = "anchor";
const FIELD_SUBTYPE: &str = "subtype";
/// 旧格式的边界条目：写入层已不再产出，读取时按等价的 op 解释。
const SUBTYPE_REVERT_BOUNDARY: &str = "revert_boundary";
/// 旧格式边界条目的锚点字段（v1 的父链指针）。
const FIELD_LEGACY_ANCHOR: &str = "parentUuid";
const FIELD_WITH: &str = "with";

/// 会话 init 条目的 `message.subtype`；这类条目固定排在输出最前，且不受 op 影响。
const PINNED_SUBTYPE: &str = "init";

/// 视图重放开关。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReplayOptions {
    /// 历史视图：返回全部内容条目（含被删除/替换的旧消息与 op 内联条目），op 不生效。
    pub keep_dead_branches: bool,
    /// 读压缩前的全量：压缩不执行消息替换，被压缩的区间原样保留，边界与摘要插在区间之后。
    pub keep_pre_compact: bool,
}

/// 重放结果。
#[derive(Debug, Default)]
pub struct Replayed {
    /// 消息记录（视图序）+ 元数据记录（文件序）。
    pub records: Vec<EntryRecord>,
    /// 非致命问题：悬空锚点、悬空区间、丢弃的内联条目等。
    pub diagnostics: Vec<Diagnostic>,
}

/// 单条诊断。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    /// 出问题的条目修订号。
    pub revision: Revision,
    /// 诊断原因。
    pub reason: String,
}

impl Diagnostic {
    fn new(revision: Revision, reason: impl Into<String>) -> Self {
        Self {
            revision,
            reason: reason.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OpKind {
    Insert,
    Delete,
    Replace,
    Rewind,
    Compact,
}

#[derive(Debug)]
pub(crate) struct OpSpec {
    pub(crate) kind: OpKind,
    pub(crate) from: Option<String>,
    pub(crate) to: Option<String>,
    pub(crate) anchor: Option<String>,
    pub(crate) with: Vec<EntryValue>,
}

/// 按文件顺序重放记录，得到当前消息视图。
pub fn replay(records: &[EntryRecord], options: &ReplayOptions) -> Replayed {
    if options.keep_dead_branches {
        return history_view(records);
    }
    replay_from(records, options.keep_pre_compact)
}

/// 对读取到的原始条目应用视图重放，返回视图记录；诊断在重放内部记录。
pub fn replay_view(records: &[EntryRecord], options: &ReplayOptions) -> Vec<EntryRecord> {
    replay(records, options).records
}

/// 对已读取的原始条目做视图重放；与 [`replay_view`] 语义相同，但消费输入并按需移动记录，
/// 不深拷贝每条 `Value`，供会话打开这类已经拥有整份记录的路径使用。
pub fn replay_owned(records: Vec<EntryRecord>, options: &ReplayOptions) -> Vec<EntryRecord> {
    if options.keep_dead_branches {
        // 历史视图主要给导出用，仍走借用版本以保持单一路径。
        return replay_view(&records, options);
    }
    replay_from_owned(records, options.keep_pre_compact)
}

/// 历史视图：内容条目按文件序，随后是每个 op 的内联条目（按 op 顺序）。
fn history_view(records: &[EntryRecord]) -> Replayed {
    let mut out = Replayed::default();
    let mut pinned: Vec<EntryRecord> = Vec::new();
    for record in records {
        // 会话 init 条目始终排在最前（`load_init` 依赖第一条就是它）。
        if is_pinned(&record.entry) {
            pinned.push(record.clone());
            continue;
        }
        match record_kind(&record.entry) {
            Some(RecordKind::Message) | Some(RecordKind::Metadata) => {
                out.records.push(record.clone());
            }
            Some(RecordKind::Branch) => {}
            Some(RecordKind::Op) => {
                let Some(spec) = parse_op(&record.entry) else {
                    out.diagnostics
                        .push(Diagnostic::new(record.revision, "unparsable op entry"));
                    continue;
                };
                for entry in spec.with {
                    match inline_record(&entry, record.revision) {
                        Ok(record) => out.records.push(record),
                        Err(reason) => out
                            .diagnostics
                            .push(Diagnostic::new(record.revision, reason)),
                    }
                }
            }
            None => {}
        }
    }
    pinned.append(&mut out.records);
    out.records = pinned;
    out
}

/// 按文件顺序重放全部记录。
fn replay_from(records: &[EntryRecord], keep_pre_compact: bool) -> Replayed {
    let mut out = Replayed::default();
    let mut pinned: Vec<EntryRecord> = Vec::new();
    let mut view: Vec<EntryRecord> = Vec::new();
    let mut metadata: Vec<EntryRecord> = Vec::new();
    let mut index = ViewIndex::default();

    for record in records {
        // 会话 init 条目不参与消息编辑：始终排在最前，op 也删不到它。
        if is_pinned(&record.entry) {
            pinned.push(record.clone());
            continue;
        }
        match record_kind(&record.entry) {
            // 分支基线指针只用于定位文件，不进入视图。
            Some(RecordKind::Branch) => {}
            Some(RecordKind::Metadata) => {
                // 旧格式的 revert 边界在这里翻译成等价的回退：截断到锚点（保留锚点本身），
                // 再把边界条目当作消息放进视图（它是视图里的那条边界消息）。
                let Some(spec) = legacy_boundary_op(&record.entry) else {
                    metadata.push(record.clone());
                    continue;
                };
                let keep = match spec.anchor.as_deref() {
                    None => 0,
                    Some(anchor) => match index.get(&view, anchor) {
                        Some(at) => at + 1,
                        None => {
                            out.diagnostics.push(Diagnostic::new(
                                record.revision,
                                format!("rewind anchor {anchor} is not in the view"),
                            ));
                            continue;
                        }
                    },
                };
                view.truncate(keep);
                rebuild_index(&view, &mut index);
                if let Some(uuid) = entry_uuid(&record.entry) {
                    index.insert(&view, uuid, view.len());
                }
                view.push(record.clone());
            }
            Some(RecordKind::Message) => {
                if let Some(uuid) = entry_uuid(&record.entry) {
                    if index.contains(&view, uuid) {
                        out.diagnostics.push(Diagnostic::new(
                            record.revision,
                            format!("duplicate uuid {uuid} on a content entry"),
                        ));
                        continue;
                    }
                    index.insert(&view, uuid, view.len());
                }
                view.push(record.clone());
            }
            Some(RecordKind::Op) => {
                let Some(spec) = parse_op(&record.entry) else {
                    out.diagnostics
                        .push(Diagnostic::new(record.revision, "unparsable op entry"));
                    continue;
                };
                // `keep_pre_compact`：压缩不执行消息替换，区间原样保留，边界与摘要插在区间之后。
                let keep_range = spec.kind == OpKind::Compact && keep_pre_compact;
                if let Err(reason) = apply_op(
                    &mut view,
                    &mut index,
                    &spec,
                    record,
                    keep_range,
                    &mut out.diagnostics,
                ) {
                    out.diagnostics
                        .push(Diagnostic::new(record.revision, reason));
                }
            }
            None => {}
        }
    }

    for diagnostic in &out.diagnostics {
        agent_telemetry::event!(Debug, "transcript replay diagnostic");
        tracing::debug!(
            target: LOG_TARGET,
            revision = diagnostic.revision,
            reason = %diagnostic.reason,
            "transcript replay diagnostic"
        );
    }
    out.records.extend(pinned);
    out.records.extend(view);
    out.records.extend(metadata);
    out
}

/// [`replay_from`] 的消费版本：内容条目直接移入视图，不 clone `Value`。
fn replay_from_owned(records: Vec<EntryRecord>, keep_pre_compact: bool) -> Vec<EntryRecord> {
    let mut pinned: Vec<EntryRecord> = Vec::new();
    let mut view: Vec<EntryRecord> = Vec::new();
    let mut metadata: Vec<EntryRecord> = Vec::new();
    let mut index = ViewIndex::default();
    let mut diagnostics: Vec<Diagnostic> = Vec::new();

    for record in records {
        if is_pinned(&record.entry) {
            pinned.push(record);
            continue;
        }
        match record_kind(&record.entry) {
            Some(RecordKind::Branch) => {}
            Some(RecordKind::Metadata) => {
                let Some(spec) = legacy_boundary_op(&record.entry) else {
                    metadata.push(record);
                    continue;
                };
                let keep = match spec.anchor.as_deref() {
                    None => 0,
                    Some(anchor) => match index.get(&view, anchor) {
                        Some(at) => at + 1,
                        None => {
                            diagnostics.push(Diagnostic::new(
                                record.revision,
                                format!("rewind anchor {anchor} is not in the view"),
                            ));
                            continue;
                        }
                    },
                };
                view.truncate(keep);
                rebuild_index(&view, &mut index);
                if let Some(uuid) = entry_uuid(&record.entry) {
                    index.insert(&view, uuid, view.len());
                }
                view.push(record);
            }
            Some(RecordKind::Message) => {
                if let Some(uuid) = entry_uuid(&record.entry) {
                    if index.contains(&view, uuid) {
                        diagnostics.push(Diagnostic::new(
                            record.revision,
                            format!("duplicate uuid {uuid} on a content entry"),
                        ));
                        continue;
                    }
                    index.insert(&view, uuid, view.len());
                }
                view.push(record);
            }
            Some(RecordKind::Op) => {
                let Some(spec) = parse_op(&record.entry) else {
                    diagnostics.push(Diagnostic::new(record.revision, "unparsable op entry"));
                    continue;
                };
                let keep_range = spec.kind == OpKind::Compact && keep_pre_compact;
                if let Err(reason) = apply_op(
                    &mut view,
                    &mut index,
                    &spec,
                    &record,
                    keep_range,
                    &mut diagnostics,
                ) {
                    diagnostics.push(Diagnostic::new(record.revision, reason));
                }
            }
            None => {}
        }
    }

    for diagnostic in &diagnostics {
        agent_telemetry::event!(Debug, "transcript replay diagnostic");
        tracing::debug!(
            target: LOG_TARGET,
            revision = diagnostic.revision,
            reason = %diagnostic.reason,
            "transcript replay diagnostic"
        );
    }
    let mut out = Vec::with_capacity(pinned.len() + view.len() + metadata.len());
    out.extend(pinned);
    out.extend(view);
    out.extend(metadata);
    out
}

/// 会话 init 条目：`type=system` 且 `subtype=init`。
///
/// 它记录会话身份（cwd、父会话、版本），不参与消息编辑：始终排在输出最前，op 也删不到它。
fn is_pinned(entry: &EntryValue) -> bool {
    entry.get(FIELD_TYPE).and_then(Value::as_str) == Some("system")
        && entry.get(FIELD_SUBTYPE).and_then(Value::as_str) == Some(PINNED_SUBTYPE)
}

/// 把 op 应用到视图；失败返回诊断原因，视图保持不变。
fn apply_op(
    view: &mut Vec<EntryRecord>,
    index: &mut ViewIndex,
    spec: &OpSpec,
    record: &EntryRecord,
    keep_range: bool,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<(), String> {
    let entries = materialize(&spec.with, record.revision, diagnostics);
    match spec.kind {
        OpKind::Insert => {
            let at = match spec.anchor.as_deref() {
                None => view.len(),
                Some(anchor) => index
                    .get(view, anchor)
                    .ok_or_else(|| format!("insert anchor {anchor} is not in the view"))?,
            };
            for (offset, entry) in entries.into_iter().enumerate() {
                let uuid = entry_uuid(&entry.entry)
                    .ok_or_else(|| "inserted entry has no uuid".to_owned())?
                    .to_owned();
                if index.contains(view, &uuid) {
                    return Err(format!("inserted uuid {uuid} already in the view"));
                }
                view.insert(at + offset, entry);
            }
            rebuild_index(view, index);
            Ok(())
        }
        OpKind::Delete => {
            let (start, end) = locate_range(view, index, spec)?;
            view.drain(start..=end);
            rebuild_index(view, index);
            Ok(())
        }
        // 压缩不替换区间：边界与摘要插在区间之后。区间末端不在视图里（从压缩边界起读、或
        // 分叉转录里源会话的区间端点被去掉）时直接追加到末尾。
        OpKind::Compact if keep_range || spec.to.is_none() => {
            let at = spec
                .to
                .as_deref()
                .and_then(|to| index.get(view, to))
                .map_or(view.len(), |at| at + 1);
            view.splice(at..at, entries);
            rebuild_index(view, index);
            Ok(())
        }
        OpKind::Replace | OpKind::Compact => {
            let (start, end) = locate_range(view, index, spec)?;
            view.splice(start..=end, entries);
            rebuild_index(view, index);
            Ok(())
        }
        OpKind::Rewind => {
            let keep = match spec.anchor.as_deref() {
                None => 0,
                Some(anchor) => index
                    .get(view, anchor)
                    .ok_or_else(|| format!("rewind anchor {anchor} is not in the view"))?,
            };
            view.truncate(keep);
            rebuild_index(view, index);
            Ok(())
        }
    }
}

/// 把内联条目变成记录；不合法的条目被丢弃（记诊断），其余照常返回。
fn materialize(
    entries: &[EntryValue],
    revision: Revision,
    diagnostics: &mut Vec<Diagnostic>,
) -> Vec<EntryRecord> {
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        match inline_record(entry, revision) {
            Ok(record) => out.push(record),
            Err(reason) => diagnostics.push(Diagnostic::new(revision, reason)),
        }
    }
    out
}

/// 单条内联条目 → 记录。要求：对象、消息类 `type`、非空 `uuid`、带 `message` 消息体；
/// 附件和扩展条目的提供方子类型在 `message.type`。
pub(crate) fn inline_record(entry: &EntryValue, revision: Revision) -> Result<EntryRecord, String> {
    let Some(fields) = entry.as_object() else {
        return Err("inline entry is not an object".to_owned());
    };
    let kind = fields.get(FIELD_TYPE).and_then(Value::as_str);
    if !matches!(
        kind,
        Some("user" | "assistant" | "system" | "attachment" | "extension")
    ) {
        return Err(format!("inline entry type {kind:?} is not a message type"));
    }
    let is_provider = matches!(kind, Some("attachment" | "extension"));
    // 内联条目来自序列化的写入形态，未经过顶层 null 剥离：判「带载荷」要看值本身。
    let Some(message) = fields.get(FIELD_MESSAGE).filter(|value| !value.is_null()) else {
        return Err(format!("inline entry has no {FIELD_MESSAGE}"));
    };
    if is_provider
        && message
            .get(FIELD_TYPE)
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
    {
        return Err("inline entry has no subtype".to_owned());
    }
    if fields
        .get(FIELD_UUID)
        .and_then(Value::as_str)
        .filter(|uuid| !uuid.is_empty())
        .is_none()
    {
        return Err("inline entry has no uuid".to_owned());
    }
    Ok(EntryRecord {
        revision,
        entry: entry.clone(),
        operation_id: None,
        created_at: entry_timestamp_millis(entry).unwrap_or(0),
    })
}

fn locate_range(
    view: &[EntryRecord],
    index: &ViewIndex,
    spec: &OpSpec,
) -> Result<(usize, usize), String> {
    let from = spec
        .from
        .as_deref()
        .ok_or_else(|| "op has no from".to_owned())?;
    let to = spec
        .to
        .as_deref()
        .ok_or_else(|| "op has no to".to_owned())?;
    let start = index
        .get(view, from)
        .ok_or_else(|| format!("range start {from} is not in the view"))?;
    let end = index
        .get(view, to)
        .ok_or_else(|| format!("range end {to} is not in the view"))?;
    if start > end {
        return Err(format!("range start {from} is after end {to}"));
    }
    Ok((start, end))
}

fn rebuild_index(view: &[EntryRecord], index: &mut ViewIndex) {
    index.clear();
    for (position, record) in view.iter().enumerate() {
        if let Some(uuid) = entry_uuid(&record.entry) {
            index.insert_first(view, uuid, position);
        }
    }
}

/// uuid 索引：正常情况下按 64 位哈希定位（不复制 uuid 字符串）；只有真的出现哈希碰撞时才
/// 退回精确字符串表，锚点定位与重复 uuid 判定的语义与原来的 `HashMap<String, usize>` 一致。
#[derive(Default)]
struct ViewIndex {
    hashed: HashMap<u64, usize>,
    exact: Option<HashMap<String, usize>>,
}

impl ViewIndex {
    fn clear(&mut self) {
        self.hashed.clear();
        self.exact = None;
    }

    fn get(&self, view: &[EntryRecord], uuid: &str) -> Option<usize> {
        if let Some(exact) = &self.exact {
            return exact.get(uuid).copied();
        }
        let position = *self.hashed.get(&uuid_hash(uuid))?;
        (entry_uuid(&view[position].entry) == Some(uuid)).then_some(position)
    }

    fn contains(&self, view: &[EntryRecord], uuid: &str) -> bool {
        self.get(view, uuid).is_some()
    }

    /// 插入并覆盖同一 uuid 的旧位置（与 `HashMap::insert` 同义）。
    fn insert(&mut self, view: &[EntryRecord], uuid: &str, position: usize) {
        if let Some(exact) = &mut self.exact {
            exact.insert(uuid.to_owned(), position);
            return;
        }
        let hash = uuid_hash(uuid);
        match self.hashed.get(&hash).copied() {
            None => {
                self.hashed.insert(hash, position);
            }
            Some(existing) if entry_uuid(&view[existing].entry) == Some(uuid) => {
                self.hashed.insert(hash, position);
            }
            Some(_) => {
                let mut exact = HashMap::with_capacity(self.hashed.len() + 1);
                for &existing_position in self.hashed.values() {
                    if let Some(existing_uuid) = entry_uuid(&view[existing_position].entry) {
                        exact.insert(existing_uuid.to_owned(), existing_position);
                    }
                }
                exact.insert(uuid.to_owned(), position);
                self.exact = Some(exact);
                self.hashed.clear();
            }
        }
    }

    /// 只在该 uuid 不存在时插入（与 `HashMap::entry(..).or_insert` 同义）。
    fn insert_first(&mut self, view: &[EntryRecord], uuid: &str, position: usize) {
        if !self.contains(view, uuid) {
            self.insert(view, uuid, position);
        }
    }
}

fn uuid_hash(uuid: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in uuid.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3_u64);
    }
    hash
}

fn entry_uuid(entry: &EntryValue) -> Option<&str> {
    entry
        .get(FIELD_UUID)
        .and_then(Value::as_str)
        .filter(|uuid| !uuid.is_empty())
}

pub(crate) fn parse_op(entry: &EntryValue) -> Option<OpSpec> {
    // 新形态：`type=operation`，操作种类写在顶层 `subtype`，载荷平铺在条目顶层。
    if let Some(kind) = entry
        .get(FIELD_SUBTYPE)
        .and_then(Value::as_str)
        .and_then(parse_op_kind)
    {
        return Some(OpSpec {
            kind,
            from: text_at(entry, FIELD_FROM),
            to: text_at(entry, FIELD_TO),
            anchor: text_at(entry, FIELD_ANCHOR),
            with: entry
                .get(FIELD_WITH)
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
        });
    }
    // 升级前的两种写法：`type=op` 或 `type=system`+`subtype=v2op`，载荷放在 `op` 对象里。
    let op = entry.get(FIELD_OP)?.as_object()?;
    let kind = parse_op_kind(op.get(FIELD_KIND)?.as_str()?)?;
    let text = |key: &str| {
        op.get(key)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let with = op
        .get(FIELD_WITH)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Some(OpSpec {
        kind,
        from: text(FIELD_FROM),
        to: text(FIELD_TO),
        anchor: text(FIELD_ANCHOR),
        with,
    })
}

/// 操作种类名称 → 枚举；未知名称返回 `None`。
fn parse_op_kind(kind: &str) -> Option<OpKind> {
    Some(match kind {
        KIND_INSERT => OpKind::Insert,
        KIND_DELETE => OpKind::Delete,
        KIND_REPLACE => OpKind::Replace,
        KIND_REWIND => OpKind::Rewind,
        KIND_COMPACT => OpKind::Compact,
        _ => return None,
    })
}

/// 条目顶层的非空字符串字段；缺失、非字符串或空串时为 `None`。
fn text_at(entry: &EntryValue, key: &str) -> Option<String> {
    entry
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// 旧格式 `revert_boundary` 条目 → 等价 op：回退到它的锚点（`anchor`，旧字段是 `parentUuid`）。
///
/// 压缩边界不在这里翻译：它是普通元数据（视图里排在消息之后），不参与消息编辑。
pub(crate) fn legacy_boundary_op(entry: &EntryValue) -> Option<OpSpec> {
    if entry.get(FIELD_TYPE).and_then(Value::as_str) != Some("system") {
        return None;
    }
    if entry.get(FIELD_SUBTYPE).and_then(Value::as_str) != Some(SUBTYPE_REVERT_BOUNDARY) {
        return None;
    }
    let anchor = entry
        .get(FIELD_ANCHOR)
        .or_else(|| entry.get(FIELD_LEGACY_ANCHOR))
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    Some(OpSpec {
        kind: OpKind::Rewind,
        from: None,
        to: None,
        anchor,
        with: Vec::new(),
    })
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session/replay/tests.rs"]
mod tests;
