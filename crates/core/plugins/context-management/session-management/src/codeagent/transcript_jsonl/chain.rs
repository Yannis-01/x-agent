//! transcript-jsonl 的链逻辑：写侧链字段赋值与读侧可达视图。
//!
//! 条目以 `uuid` / `parentUuid` 链式组织，CompactBoundary 另持 `logicalParentUuid`（指向压缩前链尾）。
//! 本模块只做纯 JSON 运算与 O(n) 索引：不读写文件、不做异步；文件 IO 由调用方负责。
//!
//! - **写侧**（上半）：[`ChainState`] 保存链尾游标、已落盘 uuid 与 `message.id` 索引；
//!   [`assign_chain`] 按赋值表补全链字段并推进游标；[`chain_state_from_records`] 从已有记录重建状态。
//! - **读侧**（下半）：[`active_leaf`] 选活动叶子（叶子 = 终端的 TranscriptMessage / RevertBoundary /
//!   CompactBoundary；终端 LegacyProgress 取其最近的非 progress 祖先）；[`reachable_view`] 自活动叶子沿
//!   `parentUuid` 回溯，再闭包并入并行块与边界后的孤儿，只返回可达条目的下标（已回退 / 死分支自然
//!   落在视图外）。

use std::collections::{HashMap, HashSet, VecDeque};

use context_management_contracts::session_management::session::transcript::transcript::{
    EntryRecord, EntryType, EntryValue, ReadOptions, Revision, TranscriptError, Uuid,
};
use serde_json::Value;

use super::format::{
    LOGICAL_PARENT_UUID, MESSAGE, PARENT_UUID, TIMESTAMP, TYPE, UUID, entry_timestamp_millis,
    entry_type,
};

const LOG_TARGET: &str = "codeagent_transcript_jsonl";

/// `type == "user"`：工具结果与用户提示共用该类别。
const USER: &str = "user";
/// 工具结果条目的 `toolUseResult` 字段。
const TOOL_USE_RESULT: &str = "toolUseResult";
/// `message.content` 中工具结果块的 `type` 取值。
const TOOL_RESULT: &str = "tool_result";
const CONTENT: &str = "content";
const ID: &str = "id";
/// user 型工具结果输入侧的来源助手 uuid；磁盘形态不含此键。
const SOURCE_TOOL_ASSISTANT_UUID: &str = "sourceToolAssistantUuid";
/// RevertBoundary 输入侧的锚点键；磁盘形态不含此键。
const ANCHOR: &str = "anchor";
const ANCHOR_UUID: &str = "Uuid";
const ANCHOR_MESSAGE_ID: &str = "MessageId";

// ---- 写侧：链状态与链字段赋值 ----

/// 写侧链状态。
///
/// `cursor` 是最近一条推进了链的条目的 uuid（无历史为 `None`）；`recorded` 由调用方在占号后维护，
/// [`assign_chain`] 只读它判重；`message_ids` 是 `message.id → uuid`，文件序首个胜出、不覆盖，
/// 供 RevertBoundary 的 `anchor.MessageId` 解析。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ChainState {
    pub cursor: Option<Uuid>,
    pub recorded: HashMap<Uuid, Revision>,
    pub message_ids: HashMap<String, Uuid>,
}

/// [`assign_chain`] 的结果：uuid 已落盘 → 重复（携带原修订）；否则携带赋好链字段、可直接编码的条目。
#[derive(Debug, Clone, PartialEq)]
pub enum ChainOutcome {
    Duplicate(Revision),
    Write(EntryValue),
}

/// 条目是否属于持有链字段、参与建链的四类。
fn is_chain_kind(kind: EntryType) -> bool {
    matches!(
        kind,
        EntryType::TranscriptMessage
            | EntryType::RevertBoundary
            | EntryType::CompactBoundary
            | EntryType::LegacyProgress
    )
}

/// 条目的链类别；非链条目与类别未知的条目返回 `None`。
fn chain_kind(entry: &EntryValue) -> Option<EntryType> {
    entry_type(entry).filter(|kind| is_chain_kind(*kind))
}

/// `message.id`：非空字符串才算，其余形态视为缺失。
fn message_id(entry: &EntryValue) -> Option<&str> {
    entry.get(MESSAGE).and_then(message_id_in)
}

/// [`message_id`] 的 `message` 对象版。
fn message_id_in(message: &Value) -> Option<&str> {
    message.get(ID)?.as_str().filter(|id| !id.is_empty())
}

/// 字段是否为非空字符串；缺失、null、空串与其他类型都算"调用方没有提供可用值"。
fn has_text(fields: &serde_json::Map<String, Value>, key: &str) -> bool {
    fields
        .get(key)
        .and_then(Value::as_str)
        .is_some_and(|text| !text.is_empty())
}

/// 是否为 user 型工具结果：`type == "user"` 且（`toolUseResult` 非 null 或 `message.content`
/// 数组里含 `type == "tool_result"` 的块）。普通用户提示两者皆无。
fn is_tool_result(entry: &EntryValue) -> bool {
    if entry.get(TYPE).and_then(Value::as_str) != Some(USER) {
        return false;
    }
    let has_tool_use_result = entry
        .get(TOOL_USE_RESULT)
        .is_some_and(|value| !value.is_null());
    has_tool_use_result
        || entry
            .get(MESSAGE)
            .and_then(|message| message.get(CONTENT))
            .and_then(Value::as_array)
            .is_some_and(|blocks| {
                blocks
                    .iter()
                    .any(|block| block.get(TYPE).and_then(Value::as_str) == Some(TOOL_RESULT))
            })
}

/// 按赋值表为一条链式条目补全 `uuid` / `timestamp` / `parentUuid` / `logicalParentUuid` 并推进游标。
///
/// - 非对象 → `BackendError`（`session_id` 为空）；非链条目 → 原样 `Write`，不动 `state`。
/// - `uuid` 不是非空字符串（缺失 / null / 空串 / 非字符串）→ `new_uuid`；补号后 `uuid ∈ recorded`
///   → `Duplicate(原修订)`，不动 `state`。
/// - `timestamp` 不是非空字符串 → `fallback_timestamp`。
/// - 赋值表：普通消息 `parentUuid = cursor`，推进；`type == "user"` 且 `sourceToolAssistantUuid`
///   为非空字符串 → `parentUuid` 取该值，推进，并移除该键（空 / null 等无效取值同样不落盘）；
///   CompactBoundary → `parentUuid = null`、`logicalParentUuid = cursor`，推进；RevertBoundary →
///   `parentUuid` 取 `anchor.Uuid`，否则 `anchor.MessageId` 查 `state.message_ids`（未命中 / 无锚 → null），
///   推进，并移除 `anchor` 键；LegacyProgress → `parentUuid = cursor`，不推进。
/// - 推进时 `cursor = uuid`，并把 `message.id`（非空字符串）以首个胜出写入 `message_ids`。
///   `isSidechain` 不做特殊处理——子代理条目由调用方以 agent 自己的 [`ChainState`] 调用本函数，
///   主链游标因此不受影响。
/// - `recorded.insert(uuid, revision)` 不在此处完成，由调用方在占号后写入。
pub fn assign_chain(
    state: &mut ChainState,
    entry: EntryValue,
    new_uuid: Uuid,
    fallback_timestamp: &str,
) -> Result<ChainOutcome, TranscriptError> {
    let kind = chain_kind(&entry);
    let Value::Object(mut fields) = entry else {
        return Err(TranscriptError::BackendError {
            session_id: String::new(),
            reason: "entry is not a JSON object".to_owned(),
        });
    };
    let Some(kind) = kind else {
        return Ok(ChainOutcome::Write(Value::Object(fields)));
    };

    if !has_text(&fields, UUID) {
        fields.insert(UUID.to_owned(), Value::String(new_uuid));
    }
    let uuid = fields[UUID]
        .as_str()
        .expect("uuid was just ensured")
        .to_owned();
    if let Some(&revision) = state.recorded.get(&uuid) {
        return Ok(ChainOutcome::Duplicate(revision));
    }
    if !has_text(&fields, TIMESTAMP) {
        fields.insert(
            TIMESTAMP.to_owned(),
            Value::String(fallback_timestamp.to_owned()),
        );
    }

    let advances = assign_parent(kind, &mut fields, state.cursor.as_ref(), &state.message_ids);
    if advances {
        let id = fields
            .get(MESSAGE)
            .and_then(message_id_in)
            .map(str::to_owned);
        if let Some(id) = id {
            state.message_ids.entry(id).or_insert_with(|| uuid.clone());
        }
        state.cursor = Some(uuid);
    }
    Ok(ChainOutcome::Write(Value::Object(fields)))
}

/// 只负责当前条目的父链规则；是否推进主/侧链游标由调用方处理。
fn assign_parent(
    kind: EntryType,
    fields: &mut serde_json::Map<String, Value>,
    cursor: Option<&Uuid>,
    message_ids: &HashMap<String, Uuid>,
) -> bool {
    let cursor_value = || cursor.cloned().map_or(Value::Null, Value::String);
    match kind {
        EntryType::CompactBoundary => {
            fields.insert(PARENT_UUID.to_owned(), Value::Null);
            fields.insert(LOGICAL_PARENT_UUID.to_owned(), cursor_value());
            true
        }
        EntryType::RevertBoundary => {
            let anchor = fields.remove(ANCHOR);
            let parent = resolve_revert_anchor(anchor.as_ref(), message_ids);
            fields.insert(PARENT_UUID.to_owned(), parent);
            true
        }
        EntryType::LegacyProgress => {
            fields.insert(PARENT_UUID.to_owned(), cursor_value());
            false
        }
        EntryType::TranscriptMessage => {
            let source = (fields.get(TYPE).and_then(Value::as_str) == Some(USER))
                .then(|| fields.remove(SOURCE_TOOL_ASSISTANT_UUID))
                .flatten();
            let parent = source
                .as_ref()
                .and_then(Value::as_str)
                .filter(|source| !source.is_empty())
                .map_or_else(cursor_value, |source| Value::String(source.to_owned()));
            fields.insert(PARENT_UUID.to_owned(), parent);
            true
        }
        _ => unreachable!("filtered by chain_kind"),
    }
}

/// 解析 RevertBoundary 的锚点：对象且 `Uuid` 为字符串 → 直接采用；否则 `MessageId` 为字符串 →
/// 查 `message_ids`（未命中 → null）；其余（缺失 / null / 非对象 / 无可用键）→ null。
fn resolve_revert_anchor(anchor: Option<&Value>, message_ids: &HashMap<String, Uuid>) -> Value {
    let Some(Value::Object(anchor)) = anchor else {
        return Value::Null;
    };
    if let Some(uuid) = anchor.get(ANCHOR_UUID).and_then(Value::as_str) {
        return Value::String(uuid.to_owned());
    }
    anchor
        .get(ANCHOR_MESSAGE_ID)
        .and_then(Value::as_str)
        .and_then(|id| message_ids.get(id))
        .map_or(Value::Null, |uuid| Value::String(uuid.clone()))
}

/// 由已落盘记录重建写侧状态。
///
/// `recorded` = 全部带 uuid 的链条目 `uuid → revision`、`message_ids` = 全部带非空 `message.id` 的
/// 链条目 `message.id → uuid`（都是文件序首个胜出）；`cursor` = 活动叶子的 uuid——活动叶子是
/// LegacyProgress（只在无叶子 / 时间戳全不可解析的回退下出现）时取其最近的非 progress 祖先，
/// 无可达祖先或叶子无 uuid 则为 `None`。
pub fn chain_state_from_records(records: &[EntryRecord]) -> ChainState {
    let mut state = ChainState::default();
    for record in records {
        if chain_kind(&record.entry).is_none() {
            continue;
        }
        let Some(uuid) = record.entry.get(UUID).and_then(Value::as_str) else {
            continue;
        };
        state
            .recorded
            .entry(uuid.to_owned())
            .or_insert(record.revision);
        if let Some(id) = message_id(&record.entry) {
            state
                .message_ids
                .entry(id.to_owned())
                .or_insert_with(|| uuid.to_owned());
        }
    }

    let index = ChainIndex::build(records, 0);
    state.cursor = pick_active_leaf(&index).and_then(|leaf| {
        let kind = index.info(leaf).kind;
        let anchor = if kind == Some(EntryType::LegacyProgress) {
            index.bridge_progress(leaf)?
        } else {
            leaf
        };
        index.info(anchor).uuid.map(str::to_owned)
    });
    state
}

// ---- 读侧：可达视图 ----

/// 读侧 O(n) 索引：只覆盖 `records[start..]`（`post_compact_only` 先截断再建链）。
struct ChainIndex<'a> {
    records: &'a [EntryRecord],
    start: usize,
    /// 下标 `i` 的条目信息存放在 `infos[i - start]`。
    infos: Vec<EntryInfo<'a>>,
    /// 链条目 `uuid → 下标`，文件序首个胜出。
    by_uuid: HashMap<&'a str, usize>,
    /// 链条目按 `parentUuid` 分组的子条目下标。
    children: HashMap<&'a str, Vec<usize>>,
    /// user 型工具结果按 `parentUuid` 分组的下标。
    tool_results: HashMap<&'a str, Vec<usize>>,
    /// 链条目按 `message.id` 分组（并行块）。
    groups: HashMap<&'a str, Vec<usize>>,
    /// 被任何链条目 `parentUuid`、或任何 CompactBoundary `logicalParentUuid` 引用到的 uuid。
    referenced: HashSet<&'a str>,
    last_compact: Option<usize>,
    last_revert: Option<usize>,
}

/// 单条记录的链字段视图；`kind == None` 表示非链条目。
struct EntryInfo<'a> {
    kind: Option<EntryType>,
    uuid: Option<&'a str>,
    parent: Option<&'a str>,
    logical: Option<&'a str>,
    message_id: Option<&'a str>,
}

impl<'a> EntryInfo<'a> {
    fn from_entry(entry: &'a EntryValue) -> Self {
        Self {
            kind: chain_kind(entry),
            uuid: entry.get(UUID).and_then(Value::as_str),
            parent: entry.get(PARENT_UUID).and_then(Value::as_str),
            logical: entry.get(LOGICAL_PARENT_UUID).and_then(Value::as_str),
            message_id: message_id(entry),
        }
    }
}

impl<'a> ChainIndex<'a> {
    /// 为 `records[start..]` 建索引；下标一律是 `records` 的全局下标。
    fn build(records: &'a [EntryRecord], start: usize) -> Self {
        let mut index = Self {
            records,
            start,
            infos: Vec::with_capacity(records.len().saturating_sub(start)),
            by_uuid: HashMap::new(),
            children: HashMap::new(),
            tool_results: HashMap::new(),
            groups: HashMap::new(),
            referenced: HashSet::new(),
            last_compact: None,
            last_revert: None,
        };
        for (i, record) in records.iter().enumerate().skip(start) {
            let entry = &record.entry;
            let info = EntryInfo::from_entry(entry);
            if let Some(kind) = info.kind {
                if let Some(uuid) = info.uuid {
                    index.by_uuid.entry(uuid).or_insert(i);
                }
                if let Some(parent) = info.parent {
                    index.children.entry(parent).or_default().push(i);
                    index.referenced.insert(parent);
                    if is_tool_result(entry) {
                        index.tool_results.entry(parent).or_default().push(i);
                    }
                }
                match kind {
                    EntryType::CompactBoundary => {
                        index.last_compact = Some(i);
                        if let Some(logical) = info.logical {
                            index.referenced.insert(logical);
                        }
                    }
                    EntryType::RevertBoundary => index.last_revert = Some(i),
                    _ => {}
                }
                if let Some(id) = info.message_id {
                    index.groups.entry(id).or_default().push(i);
                }
            }
            index.infos.push(info);
        }
        index
    }

    fn info(&self, i: usize) -> &EntryInfo<'a> {
        &self.infos[i - self.start]
    }

    fn is_chain(&self, i: usize) -> bool {
        self.info(i).kind.is_some()
    }

    /// 条目时间戳（epoch 毫秒）；不可解析为 `None`。
    fn timestamp(&self, i: usize) -> Option<u64> {
        entry_timestamp_millis(&self.records[i].entry)
    }

    /// 孤儿恢复的位置下界：最后一个 CompactBoundary 与最后一个 RevertBoundary 下标的较大者；
    /// 两者都没有时为 -1（全部允许）。
    fn lower_bound(&self) -> isize {
        self.last_compact
            .max(self.last_revert)
            .map_or(-1, |i| i as isize)
    }

    /// 沿 `target` 走到下一条：`None`（null / 缺失）→ 停；悬空（非 null 但不在索引）→ 取 `from`
    /// 文件序上一条链条目（不是上一条记录），不存在 → 停。
    fn resolve(&self, target: Option<&'a str>, from: usize) -> Option<usize> {
        let target = target?;
        self.by_uuid
            .get(target)
            .copied()
            .or_else(|| self.predecessor(from))
    }

    /// `from` 之前文件序最近的一条链条目。
    fn predecessor(&self, from: usize) -> Option<usize> {
        (self.start..from).rev().find(|&i| self.is_chain(i))
    }

    /// `i` 若是终端条目，返回它贡献的叶子下标。
    ///
    /// 终端 = 没有链条目的 `parentUuid`、也没有 CompactBoundary 的 `logicalParentUuid` 指向它
    /// （压缩前尾条目不算叶子——已沉没，设计如此）。TranscriptMessage / RevertBoundary /
    /// CompactBoundary 自己就是叶子：终端 CompactBoundary 是"压缩之后还没有新消息"时的链尾，
    /// 若不算叶子，活动叶子会落到更早的死分支终端上（R31）。终端 LegacyProgress 的叶子是沿
    /// `parentUuid` 最近的非 progress 祖先。
    fn leaf_of(&self, i: usize) -> Option<usize> {
        let info = self.info(i);
        if info.uuid.is_some_and(|uuid| self.referenced.contains(uuid)) {
            return None;
        }
        match info.kind? {
            EntryType::TranscriptMessage
            | EntryType::RevertBoundary
            | EntryType::CompactBoundary => Some(i),
            EntryType::LegacyProgress => self.bridge_progress(i),
            _ => None,
        }
    }

    /// 自 `i` 严格沿 `parentUuid` 找最近的非 progress 祖先；null / 悬空 / 成环 → `None`。
    fn bridge_progress(&self, mut i: usize) -> Option<usize> {
        let mut seen = HashSet::new();
        loop {
            if !seen.insert(i) {
                return None;
            }
            let info = self.info(i);
            if info.kind != Some(EntryType::LegacyProgress) {
                return Some(i);
            }
            i = self.by_uuid.get(info.parent?).copied()?;
        }
    }
}

/// 选活动叶子：叶子中时间戳最大者，同值取文件序后者；所有叶子时间戳都不可解析或没有叶子 →
/// 范围内文件末条链条目；没有链条目 → `None`。
fn pick_active_leaf(index: &ChainIndex) -> Option<usize> {
    let mut best: Option<(u64, usize)> = None;
    for i in index.start..index.records.len() {
        let Some(leaf) = index.leaf_of(i) else {
            continue;
        };
        let Some(stamp) = index.timestamp(leaf) else {
            continue;
        };
        let better = best.is_none_or(|(max, at)| stamp > max || (stamp == max && leaf > at));
        if better {
            best = Some((stamp, leaf));
        }
    }
    best.map(|(_, leaf)| leaf).or_else(|| {
        (index.start..index.records.len())
            .rev()
            .find(|&i| index.is_chain(i))
    })
}

/// 活动叶子的下标（见 [`pick_active_leaf`]）。后端目前只消费 [`reachable_view`]，本函数仅供测试。
#[cfg(test)]
pub fn active_leaf(records: &[EntryRecord]) -> Option<usize> {
    pick_active_leaf(&ChainIndex::build(records, 0))
}

/// 把 `i` 标记进视图并排入工作队列；已在视图中则不动。
fn admit(i: usize, in_view: &mut [bool], work: &mut VecDeque<usize>) {
    if !in_view[i] {
        in_view[i] = true;
        work.push_back(i);
    }
}

/// 自活动叶子沿链回溯，把走过的条目全部并入视图，并作为后续闭包的初始工作队列。
///
/// 到 CompactBoundary 时：`keep_pre_compact` → 改沿其 `logicalParentUuid` 继续（null 则停），否则停。
/// 重访已走过的条目视为成环：记 error 并停止，返回已走部分。
fn walk(
    index: &ChainIndex,
    leaf: Option<usize>,
    keep_pre_compact: bool,
    in_view: &mut [bool],
    work: &mut VecDeque<usize>,
) {
    let Some(mut current) = leaf else {
        return;
    };
    let mut seen = HashSet::new();
    loop {
        if !seen.insert(current) {
            let uuid = index.info(current).uuid;
            tracing::error!(
                target: LOG_TARGET,
                index = current,
                ?uuid,
                "parent chain cycle detected; returning the partial chain"
            );
            break;
        }
        admit(current, in_view, work);
        let info = index.info(current);
        let link = match info.kind {
            Some(EntryType::CompactBoundary) if keep_pre_compact => info.logical,
            Some(EntryType::CompactBoundary) => None,
            _ => info.parent,
        };
        let Some(next) = index.resolve(link, current) else {
            break;
        };
        current = next;
    }
}

/// 对工作队列闭包，直到不再增加：
/// - **孤儿恢复**：挂在视图内条目上的链条目，只要物理位置在最后一个 CompactBoundary 与最后一个
///   RevertBoundary 之后（没有 boundary 时全部允许），并入视图；LegacyProgress 只在回溯路径上
///   被容忍（见 [`walk`]），绝不作为孤儿复活；
/// - **并行块**：`message.id` 组内有链上成员时，并入链外同 `message.id` 的兄弟，以及
///   `parentUuid` 指向组内成员、位置同样在最后一个 boundary 之后的链外 user 型**工具结果**。
///
/// 两条规则交替触发（并入的条目再入队），收敛后得到同时满足两者的最小集合。
fn close_view(index: &ChainIndex, in_view: &mut [bool], work: &mut VecDeque<usize>) {
    let lower = index.lower_bound();
    let mut activated: HashSet<&str> = HashSet::new();
    while let Some(current) = work.pop_front() {
        let info = index.info(current);
        if let Some(children) = info.uuid.and_then(|uuid| index.children.get(uuid)) {
            for &child in children {
                let is_progress = index.info(child).kind == Some(EntryType::LegacyProgress);
                if child as isize > lower && !is_progress {
                    admit(child, in_view, work);
                }
            }
        }
        let Some(id) = info.message_id else {
            continue;
        };
        if !activated.insert(id) {
            continue;
        }
        let Some(members) = index.groups.get(id) else {
            continue;
        };
        for &member in members {
            let is_progress = index.info(member).kind == Some(EntryType::LegacyProgress);
            // 回退边界之前的同 ID 记录是被编辑替换的旧版本，不能当作并行块并回。
            if member as isize > lower && !is_progress {
                admit(member, in_view, work);
            }
        }
        for &member in members {
            if !in_view[member] {
                continue;
            }
            let children = index
                .info(member)
                .uuid
                .and_then(|uuid| index.tool_results.get(uuid));
            let Some(children) = children else {
                continue;
            };
            for &child in children {
                if child as isize > lower {
                    admit(child, in_view, work);
                }
            }
        }
    }
}

/// 可达视图：返回视图中记录的下标（升序）。
///
/// - `post_compact_only` → 先丢弃最后一个 CompactBoundary 之前的全部记录（含非链条目；boundary
///   本身保留），以下全部步骤只在剩余范围内进行，返回的仍是原 `records` 的下标。
/// - 非链条目恒在视图中。
/// - `keep_dead_branches` / `keep_all_leaves` → 范围内全部链条目入视图（跳过回溯与闭包）。
/// - 否则：选活动叶子 → 回溯（[`walk`]）→ 并行块与孤儿恢复闭包（[`close_view`]）。
///
/// `isSidechain` 不做特殊处理：主文件 / 子代理文件由调用方决定。
pub fn reachable_view(records: &[EntryRecord], opts: &ReadOptions) -> Vec<usize> {
    let start = if opts.post_compact_only {
        (0..records.len())
            .rev()
            .find(|&i| entry_type(&records[i].entry) == Some(EntryType::CompactBoundary))
            .unwrap_or(0)
    } else {
        0
    };
    let index = ChainIndex::build(records, start);
    let mut in_view = vec![false; records.len()];
    let mut work = VecDeque::new();
    let keep_all = opts.keep_dead_branches || opts.keep_all_leaves;
    // 非链条目恒在视图；keep_all 时链条目也全部入视图。
    for (i, slot) in in_view.iter_mut().enumerate().skip(start) {
        if keep_all || !index.is_chain(i) {
            *slot = true;
        }
    }
    if !keep_all {
        let leaf = pick_active_leaf(&index);
        walk(&index, leaf, opts.keep_pre_compact, &mut in_view, &mut work);
        close_view(&index, &mut in_view, &mut work);
    }
    (start..records.len()).filter(|&i| in_view[i]).collect()
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/transcript_jsonl/chain/tests.rs"]
mod tests;
