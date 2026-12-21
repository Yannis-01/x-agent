//! 转录条目到元数据投影的转换。
//!
//! 事实来源按优先级排列：
//! 1. `MetadataChanged` 事件（`type=attachment` + `subtype=metadata-change/{name}` + `isMute=true`）
//!    ——新写入的唯一形式；
//! 2. 存量元数据条目（`session-metadata`、`custom-title`、`ai-title`、`tag`、`agent-setting`、
//!    `worktree-state`、`thread-goal`、`pr-link` 等）——只在读取时投影成等价 KV，不追加事件，
//!    也不删除旧条目。
//!
//! 转换逻辑集中在本模块，标题 / 目录 / worktree 等业务插件不解析旧条目。

use context_management_contracts::session::session_meta::{MetaKey, MetaValue};
use context_management_contracts::transcript::is_metadata_change_subtype;
use context_management_contracts::transcript::transcript::{
    EntryRecord, EntryType, MetadataEventSource, Revision,
};
use serde_json::Value;

/// `MetadataChanged` 事件的盘上 `subtype` 前缀。
pub use context_management_contracts::transcript::METADATA_CHANGE_SUBTYPE_PREFIX;

/// 旧条目投影使用的写入方名：这些插件在目标态会通过统一 KV 写入同名键。
///
/// 取值来自契约常量，`session.children` 等读方用同一个常量取 `first_prompt`，改名时两边一起改。
pub const TITLE_PLUGIN_NAME: &str =
    context_management_contracts::session::session_meta_title::TITLE_PLUGIN_NAME;
/// 旧 `tag` 条目投影到的写入方名；`session-meta-tag` 给这个槽位补墓碑时使用。
pub const ARCHIVE_PLUGIN: &str = "session-archive";
const WORKTREE_PLUGIN: &str = "session-worktree";
const LEGACY_PLUGIN: &str = "legacy";

/// 恢复时值得读取的条目类型：元数据事实 + 需要投影的旧条目。后端据此裁剪返回集。
pub const METADATA_ENTRY_TYPES: &[EntryType] = &[
    EntryType::MetadataChanged,
    EntryType::SessionMetadata,
    EntryType::CustomTitle,
    EntryType::AiTitle,
    EntryType::LastPrompt,
    EntryType::FirstPrompt,
    EntryType::Tag,
    EntryType::AgentName,
    EntryType::AgentColor,
    EntryType::AgentSetting,
    EntryType::PrLink,
    EntryType::WorktreeState,
    EntryType::ThreadGoal,
    EntryType::Mode,
];

/// 一条转录记录投影出的元数据变更。
#[derive(Clone, Debug, PartialEq)]
pub struct ProjectedChange {
    pub key: MetaKey,
    pub value: Option<MetaValue>,
    pub source: MetadataEventSource,
    pub transcript_revision: Revision,
    /// 事件自带的元数据投影序号；旧条目为 `None`（由投影按顺序自增）。
    pub embedded_projection_revision: Option<u64>,
}

/// 把一条转录记录投影为零或多条元数据变更；非元数据条目返回空。
pub fn project_record(record: &EntryRecord) -> Vec<ProjectedChange> {
    let entry = &record.entry;
    let disk_type = entry["type"].as_str().unwrap_or_default();
    if disk_type == "attachment"
        && entry["subtype"]
            .as_str()
            .is_some_and(is_metadata_change_subtype)
    {
        return project_metadata_changed(entry, record.revision);
    }
    project_legacy(disk_type, entry, record.revision)
}

/// 新事件：字段齐全则投影一条变更；字段缺失（损坏或旧格式）时跳过。
fn project_metadata_changed(entry: &Value, revision: Revision) -> Vec<ProjectedChange> {
    let Some(plugin_name) = entry["plugin_name"].as_str() else {
        return Vec::new();
    };
    let Some(name) = entry["name"].as_str() else {
        return Vec::new();
    };
    // 旧记录没有 `deleted` 字段，用 source=delete 兼容；新记录用显式 `deleted` 区分
    // “写入 null”与“删除键”。
    let deleted =
        entry["deleted"].as_bool().unwrap_or(false) || entry["source"].as_str() == Some("delete");
    let value = if deleted {
        None
    } else {
        // 键存在但值为 null 是显式写入；键缺失按 null 值兼容旧格式。
        Some(entry.get("value").cloned().unwrap_or(Value::Null))
    };
    let source = match entry["source"].as_str() {
        Some("set") => MetadataEventSource::Set,
        Some("delete") => MetadataEventSource::Delete,
        Some("legacy_import") => MetadataEventSource::LegacyImport,
        // 缺失或无法识别时按写入处理：值仍然有效。
        _ => MetadataEventSource::Set,
    };
    vec![ProjectedChange {
        key: (plugin_name.to_owned(), name.to_owned()),
        value,
        source,
        transcript_revision: revision,
        embedded_projection_revision: entry["metadata_projection_revision"].as_u64(),
    }]
}

/// 旧条目里"一条记录 → 一个 KV"的字段形态。
#[derive(Clone, Copy)]
enum FieldKind {
    /// 只接受字符串字段。
    Text,
    /// 保留原始 JSON 形态（对象、数字、布尔等）。
    Raw,
}

/// 旧条目单值投影规则。新增一种旧条目只需在 [`LEGACY_RULES`] 里加一行。
struct LegacyRule {
    disk_type: &'static str,
    plugin: &'static str,
    name: &'static str,
    field: &'static str,
    kind: FieldKind,
}

const fn rule(
    disk_type: &'static str,
    plugin: &'static str,
    name: &'static str,
    field: &'static str,
    kind: FieldKind,
) -> LegacyRule {
    LegacyRule {
        disk_type,
        plugin,
        name,
        field,
        kind,
    }
}

/// 单值旧条目的投影表；`session-metadata`（一条记录展开多个 KV）与 `pr-link`（复合值）
/// 形状不同，保留为显式特例。
const LEGACY_RULES: &[LegacyRule] = &[
    rule(
        "custom-title",
        TITLE_PLUGIN_NAME,
        "custom_title",
        "custom_title",
        FieldKind::Text,
    ),
    rule(
        "ai-title",
        TITLE_PLUGIN_NAME,
        "ai_title",
        "ai_title",
        FieldKind::Text,
    ),
    rule(
        "last-prompt",
        TITLE_PLUGIN_NAME,
        "last_prompt",
        "last_prompt",
        FieldKind::Text,
    ),
    rule(
        "first-prompt",
        TITLE_PLUGIN_NAME,
        "first_prompt",
        "first_prompt",
        FieldKind::Text,
    ),
    rule("tag", ARCHIVE_PLUGIN, "tag", "tag", FieldKind::Text),
    rule(
        "agent-name",
        LEGACY_PLUGIN,
        "agent_name",
        "agent_name",
        FieldKind::Text,
    ),
    rule(
        "agent-color",
        LEGACY_PLUGIN,
        "agent_color",
        "agent_color",
        FieldKind::Text,
    ),
    rule(
        "agent-setting",
        LEGACY_PLUGIN,
        "agent_setting",
        "agent_setting",
        FieldKind::Text,
    ),
    rule(
        "worktree-state",
        WORKTREE_PLUGIN,
        "worktree",
        "worktree_session",
        FieldKind::Raw,
    ),
    rule(
        "thread-goal",
        LEGACY_PLUGIN,
        "thread_goal",
        "thread_goal",
        FieldKind::Raw,
    ),
    rule("mode", LEGACY_PLUGIN, "mode", "mode", FieldKind::Raw),
];

/// 旧条目：只投影可识别的字段，值保持原始 JSON 形态，不解析业务语义。
fn project_legacy(disk_type: &str, entry: &Value, revision: Revision) -> Vec<ProjectedChange> {
    match disk_type {
        // 旧版聚合元数据：对象按字段展开，非对象整体作为 `metadata` 保存。
        "session-metadata" => project_session_metadata(entry, revision),
        "pr-link" => vec![legacy_change(
            LEGACY_PLUGIN,
            "pr_link",
            pr_link_value(entry),
            revision,
        )],
        _ => match LEGACY_RULES.iter().find(|rule| rule.disk_type == disk_type) {
            Some(rule) => vec![legacy_change(
                rule.plugin,
                rule.name,
                read_legacy_field(rule, entry),
                revision,
            )],
            None => Vec::new(),
        },
    }
}

/// 旧版聚合元数据：对象按字段展开，非对象整体作为 `metadata` 保存。
fn project_session_metadata(entry: &Value, revision: Revision) -> Vec<ProjectedChange> {
    match &entry["metadata"] {
        Value::Object(fields) => fields
            .iter()
            .map(|(name, value)| legacy_change(LEGACY_PLUGIN, name, Some(value.clone()), revision))
            .collect(),
        Value::Null => Vec::new(),
        value => vec![legacy_change(
            LEGACY_PLUGIN,
            "metadata",
            Some(value.clone()),
            revision,
        )],
    }
}

fn pr_link_value(entry: &Value) -> Option<MetaValue> {
    entry.get("pr_url").and_then(Value::as_str).map(|url| {
        serde_json::json!({
            "number": entry.get("pr_number"),
            "url": url,
            "repository": entry.get("pr_repository"),
        })
    })
}

fn read_legacy_field(rule: &LegacyRule, entry: &Value) -> Option<MetaValue> {
    match rule.kind {
        FieldKind::Text => string_field(entry, rule.field),
        FieldKind::Raw => optional_field(entry, rule.field),
    }
}

fn legacy_change(
    plugin: &str,
    name: &str,
    value: Option<MetaValue>,
    revision: Revision,
) -> ProjectedChange {
    ProjectedChange {
        key: (plugin.to_owned(), name.to_owned()),
        value,
        source: MetadataEventSource::LegacyImport,
        transcript_revision: revision,
        embedded_projection_revision: None,
    }
}

fn string_field(entry: &Value, field: &str) -> Option<MetaValue> {
    entry
        .get(field)
        .and_then(Value::as_str)
        .map(|text| Value::String(text.to_owned()))
}

fn optional_field(entry: &Value, field: &str) -> Option<MetaValue> {
    match entry.get(field) {
        None | Some(Value::Null) => None,
        Some(value) => Some(value.clone()),
    }
}
