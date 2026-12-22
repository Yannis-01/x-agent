//! transcript-jsonl 的磁盘行编解码：字段名常量、条目分类、按行切分、记录解析与编码。
//!
//! 本模块只做纯字节与 JSON 运算：不读写文件、不做异步；文件 IO 由调用方负责。

use context_management_contracts::transcript::EntryTypeExt;
use context_management_contracts::transcript::transcript::{
    EntryRecord, EntryType, EntryValue, Revision,
};
use serde::ser::{SerializeMap, SerializeSeq};
use serde::{Serialize, Serializer};
use serde_json::Value;

use super::time::parse_iso8601_millis;

/// 条目类别判别字段。
pub const TYPE: &str = "type";
/// v2 操作条目的 `type` 取值。
pub const TYPE_OP: &str = "op";
/// 操作条目的 `type` 取值：顶层 `subtype` 是操作种类。
pub const TYPE_OPERATION: &str = "operation";
/// 分支基线指针行的 `type` 取值（branch 形态 fork 的头部指针）。
pub const TYPE_BRANCH: &str = "branch";
/// 当前磁盘格式版本。
pub const FORMAT_VERSION: u64 = 2;
/// 文件格式版本字段：写在文件第一条条目上，取值见 [`FORMAT_VERSION`]。
pub const FORMAT: &str = "format";
/// 分支基线指针行：指向的父会话 ID。
pub const PARENT_SESSION_ID: &str = "parentSessionId";
/// 分支基线指针行：父会话的基线边界（只取修订小于该值的父记录）。
pub const PARENT_REVISION: &str = "parentRevision";
/// 子类别判别字段：system 条目用它区分边界与普通系统消息。
pub const SUBTYPE: &str = "subtype";
/// 条目自身的 UUID。
pub const UUID: &str = "uuid";
/// 物理父条目的 UUID。
#[cfg(test)]
pub const PARENT_UUID: &str = "parentUuid";
/// 逻辑父条目的 UUID。
#[cfg(test)]
pub const LOGICAL_PARENT_UUID: &str = "logicalParentUuid";
/// 内部修订号：保证写入失败留下的修订空洞在重读时不被重新编号；读取时剥离，不暴露给调用方。
pub const INTERNAL_REVISION: &str = "revision";
/// Legacy v2 revision key that existing Runtime histories carry on disk.
///
/// Read-only compatibility: the parser and write-side scan recognize this key so
/// already persisted files keep their revision numbering.  Writers must never emit
/// it (`!828`): [`INTERNAL_REVISION`] is the only write key, and append strips this
/// key from caller-supplied entries before encoding.
pub const LEGACY_INTERNAL_REVISION: &str = "_codeagentRevision";
/// 内部消息计数（`msg_count`）：写入端为每条记录写入截至本条（含）的累积消息数，列表摘要从
/// 尾行直接读取；读取时剥离，不暴露给调用方。
pub const INTERNAL_MESSAGE_COUNT: &str = "msg_count";
/// ISO 8601 写入戳。
pub const TIMESTAMP: &str = "timestamp";
/// 是否为旁链条目。
pub const IS_SIDECHAIN: &str = "isSidechain";
/// 子代理 ID。
pub const AGENT_ID: &str = "agentId";
/// 是否为元数据条目。
pub const IS_META: &str = "isMeta";
/// 会话 ID。
#[allow(
    dead_code,
    reason = "磁盘字段名表的一员；sessionId 由契约层写入条目，后端自身不读写该键"
)]
pub const SESSION_ID: &str = "sessionId";
/// 消息体。
#[allow(
    dead_code,
    reason = "磁盘字段名表的一员；生产代码的 message 解析已内联在解析/快扫函数中"
)]
pub const MESSAGE: &str = "message";

/// The source of a record revision.  This is kept separate from `EntryRecord`
/// because both internal revision keys are stripped before a record is exposed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RevisionSource {
    Fallback,
    Modern,
    Legacy,
}

/// 落盘行顶层最先写出的键，按此顺序；条目里没有的键跳过。
const LEADING_KEYS: [&str; 6] = [
    TYPE,
    SUBTYPE,
    UUID,
    TIMESTAMP,
    INTERNAL_REVISION,
    LEGACY_INTERNAL_REVISION,
];

/// 按 `type` / `subtype` 判定条目类别。
///
/// `subtype` 缺失、为 null 或不是字符串时按缺失处理；`type` 缺失或不是字符串、
/// 值不是对象、类别未知时返回 `None`。
pub fn entry_type(value: &EntryValue) -> Option<EntryType> {
    let disk_type = value.get(TYPE)?.as_str()?;
    let subtype = value.get(SUBTYPE).and_then(Value::as_str);
    EntryType::from_disk(disk_type, subtype)
}

/// v2 的记录分类：分支基线指针 / 操作条目 / 消息条目 / 元数据条目。
///
/// `branch` 与 `op` 是 v2 新增的顶层类别，契约的 `EntryType::from_disk` 不认识它们；
/// 分类必须在调用契约之前完成，否则整行会被当成未知条目丢弃。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordKind {
    /// `{"type":"branch","parentSessionId":…,"parentRevision":…}` 分支基线指针。
    Branch,
    /// `{"type":"op","op":{…}}` 操作条目。
    Op,
    /// 会话消息（`TranscriptMessage`）。
    Message,
    /// 不进消息视图的元数据条目。
    Metadata,
}

/// v2 记录分类；`type` 缺失/非字符串/未知时为 `None`。
pub fn record_kind(value: &EntryValue) -> Option<RecordKind> {
    let disk_type = value.get(TYPE)?.as_str()?;
    let subtype = value.get(SUBTYPE).and_then(Value::as_str);
    match (disk_type, subtype) {
        (TYPE_BRANCH, _) => Some(RecordKind::Branch),
        // `type=operation` 是操作条目；`op` 与 `system`+`v2op` 是升级前的两种写法。
        (TYPE_OPERATION, _) => Some(RecordKind::Op),
        (TYPE_OP, _) | ("system", Some(super::OP_SUBTYPE)) => Some(RecordKind::Op),
        _ => entry_type(value).map(|kind| match kind {
            EntryType::TranscriptMessage => RecordKind::Message,
            _ => RecordKind::Metadata,
        }),
    }
}

/// 分支基线指针行的载荷。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchHead {
    /// 父会话 ID。
    pub parent_session_id: String,
    /// 父会话的基线边界：只取修订小于该值的父记录。
    pub parent_revision: u64,
}

/// 读取分支基线指针；记录不是分支指针行或字段缺失时返回 `None`。
pub fn branch_head(value: &EntryValue) -> Option<BranchHead> {
    if record_kind(value) != Some(RecordKind::Branch) {
        return None;
    }
    Some(BranchHead {
        parent_session_id: value.get(PARENT_SESSION_ID)?.as_str()?.to_owned(),
        parent_revision: value.get(PARENT_REVISION)?.as_u64()?,
    })
}

/// 分支基线指针行的落盘形态。
pub fn branch_entry(parent_session_id: &str, parent_revision: u64) -> EntryValue {
    serde_json::json!({
        TYPE: TYPE_BRANCH,
        FORMAT: FORMAT_VERSION,
        PARENT_SESSION_ID: parent_session_id,
        PARENT_REVISION: parent_revision,
    })
}

/// 条目声明的文件格式版本：文件第一条条目带 `format` 时给出，缺失或不是数字时返回 `None`。
///
/// 版本号写在文件第一条条目上（普通会话是 init 条目，分支会话是基线指针，克隆或子代理文件是
/// 第一条复制/写入的条目），不再单占一行。
pub fn format_version(value: &EntryValue) -> Option<u64> {
    value.get(FORMAT).and_then(Value::as_u64)
}

/// 剥离顶层值为 null 的键；嵌套对象内的 null 与其他取值原样保留，非对象值原样返回。
pub fn normalize_entry(mut value: EntryValue) -> EntryValue {
    if let Value::Object(fields) = &mut value {
        fields.retain(|_, field| !field.is_null());
    }
    value
}

/// 按 `\n` 切分出完整行并剥离行尾的一个 `\r`（CRLF）；空行保留为空切片。
///
/// 返回 `(行切片, 是否丢弃了末尾半行)`：只返回以 `\n` 结尾的完整行。输入不以 `\n` 结尾时，
/// 最后一个 `\n` 之后的字节是没有换行符结尾的半行，**被丢弃**且标志为 `true`；
/// 以 `\n` 结尾时标志为 `false`；空输入返回 `([], false)`。
/// `\n` 不会出现在多字节 UTF-8 序列内部，按字节切分不破坏字符。
pub fn split_lines(bytes: &[u8]) -> (Vec<&[u8]>, bool) {
    if bytes.is_empty() {
        return (Vec::new(), false);
    }
    let has_partial_tail = bytes.last() != Some(&b'\n');
    let mut lines: Vec<&[u8]> = bytes.split(|byte| *byte == b'\n').map(strip_cr).collect();
    // split 的最后一段要么是以 `\n` 结尾多出的空尾段，要么是未终止的半行；两者都不是完整行。
    lines.pop();
    (lines, has_partial_tail)
}

/// 去掉行尾的一个 `\r`。
fn strip_cr(line: &[u8]) -> &[u8] {
    if line.last() == Some(&b'\r') {
        &line[..line.len() - 1]
    } else {
        line
    }
}

/// 解析一行 JSON 为记录；空行、JSON 解析失败、非对象或类别未知的行返回 `None`。
///
/// 行内修订号原样透传；优先读取当前 `revision`，兼容读取 Runtime v2 的
/// `_codeagentRevision`；`created_at` 取自 `timestamp` 字段，缺失或无法解析时为 0；
/// `operation_id` 恒为 `None`。
pub fn parse_record(line: &[u8], revision: Revision) -> Option<EntryRecord> {
    parse_record_with_message_count(line, revision).map(|(record, _)| record)
}

/// Like [`parse_record`], but also reports which on-disk revision key was used.
/// Both internal keys are removed from the returned entry.
pub(crate) fn parse_record_with_revision_source(
    line: &[u8],
    revision: Revision,
) -> Option<(EntryRecord, RevisionSource)> {
    parse_record_with_message_count_and_source(line, revision)
        .map(|(record, _, source)| (record, source))
}

/// 解析一行 JSON 为记录，并取出写入端随行携带的累积消息数（缺省或非无符号整数时为 `None`）。
///
/// 两个内部字段（修订号与累积消息数）都会从返回值里剥离；其余语义同 [`parse_record`]。
pub(crate) fn parse_record_with_message_count(
    line: &[u8],
    revision: Revision,
) -> Option<(EntryRecord, Option<u64>)> {
    parse_record_with_message_count_and_source(line, revision)
        .map(|(record, count, _)| (record, count))
}

fn parse_record_with_message_count_and_source(
    line: &[u8],
    revision: Revision,
) -> Option<(EntryRecord, Option<u64>, RevisionSource)> {
    if line.iter().all(u8::is_ascii_whitespace) {
        return None;
    }
    let mut value: EntryValue = serde_json::from_slice(line).ok()?;
    record_kind(&value)?;
    let created_at = entry_timestamp_millis(&value).unwrap_or(0);
    let (revision, message_count, source) =
        value
            .as_object_mut()
            .map_or((revision, None, RevisionSource::Fallback), |fields| {
                // Prefer the current key when both keys are present, regardless of
                // their order in the JSON object.  A null/invalid current key does
                // not hide a valid legacy value.
                let modern = fields
                    .remove(INTERNAL_REVISION)
                    .and_then(|revision| revision.as_u64());
                let legacy = fields
                    .remove(LEGACY_INTERNAL_REVISION)
                    .and_then(|revision| revision.as_u64());
                let (revision, source) = match (modern, legacy) {
                    (Some(revision), _) => (revision, RevisionSource::Modern),
                    (None, Some(revision)) => (revision, RevisionSource::Legacy),
                    (None, None) => (revision, RevisionSource::Fallback),
                };
                let message_count = fields
                    .remove(INTERNAL_MESSAGE_COUNT)
                    .and_then(|count| count.as_u64());
                (revision, message_count, source)
            });
    Some((
        EntryRecord {
            revision,
            entry: value,
            operation_id: None,
            created_at,
        },
        message_count,
        source,
    ))
}

/// 一条记录贡献的消息数：消息条目 1 条；操作条目按内联消息数计；其余 0。
pub(crate) fn entry_message_count(entry: &EntryValue) -> u64 {
    match record_kind(entry) {
        Some(RecordKind::Message) => 1,
        Some(RecordKind::Op) => entry
            .get("op")
            .and_then(|op| op.get("with"))
            .and_then(Value::as_array)
            .map_or(0, |with| with.len() as u64),
        Some(RecordKind::Branch | RecordKind::Metadata) | None => 0,
    }
}

/// 编码为一行：紧凑 JSON + 末尾 `\n`。
///
/// 顶层先按 [`LEADING_KEYS`] 写 `type`、`subtype`、`uuid`、`timestamp` 以及当前/兼容修订键，便于按行
/// 浏览与检索；
/// 其余键（含嵌套对象里的键）按键名排序排在其后。读取方按键取值，不依赖键序。
pub fn encode_line(value: &EntryValue) -> Vec<u8> {
    // 序列化 serde_json::Value 不会失败：键恒为字符串、数字有限、底层写入 Vec 无 IO。
    let mut line =
        serde_json::to_vec(&LeadingKeys(value)).expect("serializing serde_json::Value cannot fail");
    line.push(b'\n');
    line
}

/// 按固定键序序列化条目：先写 [`LEADING_KEYS`] 中出现的顶层键，再按键名排序写其余键；
/// 键对应的值经 [`SortedValue`] 写出。
///
/// 键显式排序，不依赖 `serde_json::Map` 自身的顺序：工作区里其他 crate 启用
/// `serde_json/preserve_order` 后，映射会保持插入顺序，落盘的行格式不应随之变化。
struct LeadingKeys<'a>(&'a EntryValue);

impl Serialize for LeadingKeys<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let Some(fields) = self.0.as_object() else {
            // 非对象条目没有键序可言，原样写出。
            return self.0.serialize(serializer);
        };
        let mut map = serializer.serialize_map(Some(fields.len()))?;
        for key in LEADING_KEYS {
            if let Some(value) = fields.get(key) {
                map.serialize_entry(key, &SortedValue(value))?;
            }
        }
        for key in sorted_keys(fields) {
            if !LEADING_KEYS.contains(&key) {
                map.serialize_entry(key, &SortedValue(&fields[key]))?;
            }
        }
        map.end()
    }
}

/// 对象的键名按字典序排列。
fn sorted_keys(fields: &serde_json::Map<String, Value>) -> Vec<&str> {
    let mut keys: Vec<&str> = fields.keys().map(String::as_str).collect();
    keys.sort_unstable();
    keys
}

/// 按键名排序写出任意 JSON 值：对象的各层键都排序，数组保持元素顺序，标量原样写出。
struct SortedValue<'a>(&'a Value);

impl Serialize for SortedValue<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            Value::Object(fields) => {
                let keys = sorted_keys(fields);
                let mut map = serializer.serialize_map(Some(keys.len()))?;
                for key in keys {
                    map.serialize_entry(key, &SortedValue(&fields[key]))?;
                }
                map.end()
            }
            Value::Array(items) => {
                let mut sequence = serializer.serialize_seq(Some(items.len()))?;
                for item in items {
                    sequence.serialize_element(&SortedValue(item))?;
                }
                sequence.end()
            }
            scalar => scalar.serialize(serializer),
        }
    }
}

/// 读取 `timestamp` 字段并解析为 epoch 毫秒；字段缺失、非字符串或无法解析时返回 `None`。
pub fn entry_timestamp_millis(value: &EntryValue) -> Option<u64> {
    parse_iso8601_millis(value.get(TIMESTAMP)?.as_str()?)
}

/// 行内顶层判别信息：不做完整 JSON 解析，只扫描顶层 `type` / `subtype` / `revision`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineTags {
    /// 按 `type` / `subtype` 判定的条目类别，与 [`entry_type`] 同源。
    pub entry_type: Option<EntryType>,
    /// 顶层是否带可用的行内修订号（现代写入格式）。
    pub has_inline_revision: bool,
}

/// 只扫描一行顶层字段来预判条目类别与行内修订号，用于 `select` / 跳过快照的提前剔除。
///
/// 返回 `None` 表示不能可靠判别（不是 JSON 对象、键值含转义、重复键或结构异常），
/// 调用方必须回退到完整 JSON 解析。扫描不构建 `Value`，只走一遍字节。
pub fn scan_line_tags(line: &[u8]) -> Option<LineTags> {
    scan_line_tags_with_revision_source(line).map(|(tags, _)| tags)
}

fn scan_line_tags_with_revision_source(line: &[u8]) -> Option<(LineTags, RevisionSource)> {
    let mut at = skip_json_ws(line, 0);
    if line.get(at) != Some(&b'{') {
        return None;
    }
    at += 1;
    let mut disk_type: Option<Option<&[u8]>> = None;
    let mut subtype: Option<Option<&[u8]>> = None;
    let mut modern_revision: Option<bool> = None;
    let mut legacy_revision: Option<bool> = None;
    loop {
        at = skip_json_ws(line, at);
        if line.get(at) == Some(&b'}') {
            at += 1;
            break;
        }
        if line.get(at) != Some(&b'"') {
            return None;
        }
        let (key, next) = scan_plain_string(line, at)?;
        at = skip_json_ws(line, next);
        if line.get(at) != Some(&b':') {
            return None;
        }
        at = skip_json_ws(line, at + 1);
        match key {
            b"type" => {
                if disk_type.is_some() {
                    return None;
                }
                let (value, next) = scan_string_or_skip(line, at)?;
                disk_type = Some(value);
                at = next;
            }
            b"subtype" => {
                if subtype.is_some() {
                    return None;
                }
                let (value, next) = scan_string_or_skip(line, at)?;
                subtype = Some(value);
                at = next;
            }
            b"revision" => {
                if modern_revision.is_some() {
                    return None;
                }
                let (flag, next) = scan_inline_revision(line, at)?;
                modern_revision = Some(flag);
                at = next;
            }
            b"_codeagentRevision" => {
                if legacy_revision.is_some() {
                    return None;
                }
                let (flag, next) = scan_inline_revision(line, at)?;
                legacy_revision = Some(flag);
                at = next;
            }
            _ => at = skip_json_value(line, at)?,
        }
        at = skip_json_ws(line, at);
        match line.get(at) {
            Some(b',') => at += 1,
            Some(b'}') => {
                at += 1;
                break;
            }
            _ => return None,
        }
    }
    if skip_json_ws(line, at) != line.len() {
        return None;
    }
    let disk_type = match disk_type {
        Some(Some(bytes)) => Some(std::str::from_utf8(bytes).ok()?),
        _ => None,
    };
    let subtype = match subtype {
        Some(Some(bytes)) => Some(std::str::from_utf8(bytes).ok()?),
        _ => None,
    };
    let revision_source = if modern_revision == Some(true) {
        RevisionSource::Modern
    } else if legacy_revision == Some(true) {
        RevisionSource::Legacy
    } else {
        RevisionSource::Fallback
    };
    Some((
        LineTags {
            entry_type: disk_type.and_then(|disk_type| EntryType::from_disk(disk_type, subtype)),
            has_inline_revision: !matches!(revision_source, RevisionSource::Fallback),
        },
        revision_source,
    ))
}


/// 只看行首的 `type`（`type=system` / `type=attachment` 时继续找紧随其后的顶层 `subtype`）
/// 预判条目类别。
///
/// 写入端把 `type` / `subtype` 排在最前；命中这个形状时只需扫描行首一小段而不是整行。
/// 返回 `None` 表示形状不符合（缺少 `type`、含转义等），调用方应回退到 [`scan_line_tags`]。
pub fn scan_line_type_prefix(line: &[u8]) -> Option<Option<EntryType>> {
    let at = skip_json_ws(line, 0);
    if line.get(at) != Some(&b'{') {
        return None;
    }
    let at = skip_json_ws(line, at + 1);
    let (key, next) = scan_plain_string(line, at)?;
    if key != b"type" {
        return None;
    }
    let at = skip_json_ws(line, next);
    if line.get(at) != Some(&b':') {
        return None;
    }
    let at = skip_json_ws(line, at + 1);
    let (disk_type, next) = scan_plain_string(line, at)?;
    let disk_type = std::str::from_utf8(disk_type).ok()?;
    let mut at = skip_json_ws(line, next);
    if !matches!(disk_type, "system" | "attachment") {
        return Some(EntryType::from_disk(disk_type, None));
    }
    if line.get(at) != Some(&b',') {
        return (line.get(at) == Some(&b'}')).then(|| EntryType::from_disk(disk_type, None));
    }
    at += 1;
    loop {
        at = skip_json_ws(line, at);
        if line.get(at) == Some(&b'}') {
            return Some(EntryType::from_disk(disk_type, None));
        }
        if line.get(at) != Some(&b'"') {
            return None;
        }
        let (key, next) = scan_plain_string(line, at)?;
        at = skip_json_ws(line, next);
        if line.get(at) != Some(&b':') {
            return None;
        }
        at = skip_json_ws(line, at + 1);
        if key == b"subtype" {
            let (value, next) = scan_string_or_skip(line, at)?;
            let subtype = match value {
                Some(bytes) => Some(std::str::from_utf8(bytes).ok()?),
                None => None,
            };
            return Some(EntryType::from_disk(disk_type, subtype));
        }
        if key == b"message" {
            // 消息体之前的顶层字段里没有 subtype：按缺失处理（后面再出现同名字段属异常输入，
            // 由完整解析路径的重复键规则兜底；快速路径只在首条记录已校验后的现代行上启用）。
            return Some(EntryType::from_disk(disk_type, None));
        }
        at = skip_json_value(line, at)?;
        at = skip_json_ws(line, at);
        match line.get(at) {
            Some(b',') => at += 1,
            Some(b'}') => return Some(EntryType::from_disk(disk_type, None)),
            _ => return None,
        }
    }
}

/// 跳过 JSON 空白字符。
fn skip_json_ws(line: &[u8], mut at: usize) -> usize {
    while matches!(line.get(at), Some(b' ' | b'\t' | b'\r' | b'\n')) {
        at += 1;
    }
    at
}

/// 扫描一个不含转义的 JSON 字符串，返回（内部字节, 结束引号之后的下标）。
fn scan_plain_string(line: &[u8], at: usize) -> Option<(&[u8], usize)> {
    if line.get(at) != Some(&b'"') {
        return None;
    }
    let start = at + 1;
    let mut index = start;
    while let Some(byte) = line.get(index).copied() {
        match byte {
            b'"' => return Some((&line[start..index], index + 1)),
            b'\\' | 0..=0x1f => return None,
            _ => index += 1,
        }
    }
    None
}

/// 从值起点取字符串；值不是字符串时跳过它并返回 `None`（与 `as_str()` 的缺失语义一致）。
fn scan_string_or_skip(line: &[u8], at: usize) -> Option<(Option<&[u8]>, usize)> {
    if line.get(at) == Some(&b'"') {
        let (value, next) = scan_plain_string(line, at)?;
        Some((Some(value), next))
    } else {
        Some((None, skip_json_value(line, at)?))
    }
}

/// 顶层 `revision` 是否为可用的无符号整数；不是时照常跳过该值并返回 `false`。
///
/// 与完整解析的 `as_u64()` 同口径：超出 `u64` 范围的数字串视为无效（返回 `false`），
/// 由调用方回退到完整解析 / 按位置编号，不能被快扫误判为有效行内修订号。
fn scan_inline_revision(line: &[u8], at: usize) -> Option<(bool, usize)> {
    let mut index = at;
    while line.get(index).is_some_and(u8::is_ascii_digit) {
        index += 1;
    }
    let valid = index > at
        && matches!(
            line.get(index),
            None | Some(b',' | b'}' | b' ' | b'\t' | b'\r' | b'\n')
        )
        && std::str::from_utf8(&line[at..index])
            .ok()
            .and_then(|digits| digits.parse::<u64>().ok())
            .is_some();
    if valid {
        return Some((true, index));
    }
    Some((false, skip_json_value(line, at)?))
}

/// 跳过一个 JSON 值（只找值边界，不做完整校验）；结构异常返回 `None`。
fn skip_json_value(line: &[u8], at: usize) -> Option<usize> {
    let at = skip_json_ws(line, at);
    match line.get(at).copied()? {
        b'"' => skip_json_string(line, at),
        b'{' | b'[' => skip_json_container(line, at),
        b't' => expect_literal(line, at, b"true"),
        b'f' => expect_literal(line, at, b"false"),
        b'n' => expect_literal(line, at, b"null"),
        b'-' | b'0'..=b'9' => skip_json_number(line, at),
        _ => None,
    }
}

fn expect_literal(line: &[u8], at: usize, literal: &[u8]) -> Option<usize> {
    line[at..]
        .starts_with(literal)
        .then_some(at + literal.len())
}

fn skip_json_number(line: &[u8], mut at: usize) -> Option<usize> {
    while let Some(byte) = line.get(at).copied() {
        match byte {
            b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9' => at += 1,
            _ => break,
        }
    }
    Some(at)
}

fn skip_json_string(line: &[u8], at: usize) -> Option<usize> {
    let mut index = at + 1;
    while let Some(byte) = line.get(index).copied() {
        match byte {
            b'"' => return Some(index + 1),
            b'\\' => index += 2,
            _ => index += 1,
        }
    }
    None
}

fn skip_json_container(line: &[u8], at: usize) -> Option<usize> {
    let mut depth: usize = 0;
    let mut index = at;
    while let Some(byte) = line.get(index).copied() {
        match byte {
            b'"' => index = skip_json_string(line, index)?,
            b'{' | b'[' => {
                depth += 1;
                index += 1;
            }
            b'}' | b']' => {
                depth = depth.checked_sub(1)?;
                index += 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => index += 1,
        }
    }
    None
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/transcript_jsonl/format/tests.rs"]
mod tests;

/// 最后一个 `compact` op（新形态）或旧形态的 `compact_boundary` 条目在记录中的下标。
///
/// 这是记录层的判别，只服务 fork 复制「从压缩边界开始」的片段选择，不做任何视图重放。
pub fn last_compact_index(records: &[EntryRecord]) -> Option<usize> {
    records
        .iter()
        .enumerate()
        .rev()
        .find_map(|(index, record)| {
            let is_compact_op = record_kind(&record.entry) == Some(RecordKind::Op)
                && is_compact_op_entry(&record.entry);
            let is_legacy_boundary = record.entry.get(SUBTYPE).and_then(Value::as_str)
                == Some(LEGACY_COMPACT_BOUNDARY_SUBTYPE);
            (is_compact_op || is_legacy_boundary).then_some(index)
        })
}

/// 旧格式的压缩边界 `subtype` 取值。
const LEGACY_COMPACT_BOUNDARY_SUBTYPE: &str = "compact_boundary";

/// `op` 条目的操作种类是否为 `compact`。
fn is_compact_op_entry(entry: &EntryValue) -> bool {
    const COMPACT: &str = "compact";
    const FIELD_OP: &str = "op";
    const FIELD_KIND: &str = "kind";
    // 新形态：`type=operation`，操作种类写在顶层 `subtype`。
    if entry.get(SUBTYPE).and_then(Value::as_str) == Some(COMPACT) {
        return true;
    }
    // 升级前的写法：载荷放在 `op` 对象里。
    entry
        .get(FIELD_OP)
        .and_then(|op| op.get(FIELD_KIND))
        .and_then(Value::as_str)
        == Some(COMPACT)
}
