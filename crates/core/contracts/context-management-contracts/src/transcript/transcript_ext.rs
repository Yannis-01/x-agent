//! 构造和读取转录条目的方法。契约仓只定义数据结构，这些方法在 Core 这边实现；
//! 使用方把需要的 trait 引入作用域后，按 `EntryType::from_disk(..)` 的形式调用。

use std::collections::BTreeMap;

use serde_json::Value;

use crate::context::context_token_meter::NormalizedTokenUsage;
use crate::session::ParentType;
use crate::transcript::transcript::{
    ChainEntryInput, ConversationEntryInput, EntryType, MessageFlags, MessagePayload,
    OperationEntryInput, OperationKind, PartKind, ProviderEntryInput, SessionInitEntryInput,
    SystemEntryInput, UsagePayload,
};

// 普通条目只在这里声明一次磁盘标签；读写两侧使用同一份映射。
// 消息角色和 system 边界有二级判别，单独处理，避免把不同语义塞进普通条目表。
macro_rules! entry_disk_tags {
    ($($variant:ident => $tag:literal),+ $(,)?) => {
        impl EntryTypeExt for EntryType {
            /// 磁盘判别：(type, subtype?) → 条目类别；未知 type 返回 None。
            fn from_disk(disk_type: &str, subtype: Option<&str>) -> Option<Self> {
                match (disk_type, subtype) {
                    ("system", Some("revert_boundary")) => Some(Self::RevertBoundary),
                    ("system", Some("compact_boundary")) => Some(Self::CompactBoundary),
                    ("system", Some("metadata_changed")) => Some(Self::MetadataChanged),
                    ("system", Some("init")) => Some(Self::SessionInit),
                    ("user" | "assistant" | "system" | "tool" | "attachment" | "extension", _) => {
                        Some(Self::TranscriptMessage)
                    }
                    ("operation", _) => Some(Self::Operation),
                    $(($tag, _) => Some(Self::$variant),)+
                    _ => None,
                }
            }

            /// 非消息条目的磁盘类型与可选 system subtype；消息类型由具体角色决定。
            fn disk_tag(self) -> Option<(&'static str, Option<&'static str>)> {
                match self {
                    Self::TranscriptMessage => None,
                    Self::RevertBoundary => Some(("system", Some("revert_boundary"))),
                    Self::CompactBoundary => Some(("system", Some("compact_boundary"))),
                    Self::MetadataChanged => Some(("system", Some("metadata_changed"))),
                    Self::SessionInit => Some(("system", Some("init"))),
                    Self::Operation => Some(("operation", None)),
                    $(Self::$variant => Some(($tag, None)),)+
                }
            }
        }
    };
}

entry_disk_tags! {
    Summary => "summary",
    CustomTitle => "custom-title",
    AiTitle => "ai-title",
    LastPrompt => "last-prompt",
    FirstPrompt => "first-prompt",
    TaskSummary => "task-summary",
    Tag => "tag",
    AgentName => "agent-name",
    AgentColor => "agent-color",
    AgentSetting => "agent-setting",
    PrLink => "pr-link",
    FileHistorySnapshot => "file-history-snapshot",
    AttributionSnapshot => "attribution-snapshot",
    QueueOperation => "queue-operation",
    InferenceMetrics => "inference-metrics",
    Mode => "mode",
    WorktreeState => "worktree-state",
    ContentReplacement => "content-replacement",
    ThreadGoal => "thread-goal",
    PendingGoalReplacement => "pending-goal-replacement",
    SessionMetadata => "session-metadata",
    SessionTokensAccumulated => "session-tokens-accumulated",
    LegacyProgress => "progress",
}

/// 条目的磁盘判别。
pub trait EntryTypeExt: Sized + Copy {
    /// 磁盘判别：(type, subtype?) → 条目类别；未知 type 返回 `None`。
    fn from_disk(disk_type: &str, subtype: Option<&str>) -> Option<Self>;

    /// 非消息条目的磁盘类型与可选 system subtype；消息类型由具体角色决定。
    fn disk_tag(self) -> Option<(&'static str, Option<&'static str>)>;
}

/// 构造消息条目的 `message`。
pub trait MessagePayloadExt: Sized {
    /// 用内容块构造消息内容，其余字段取默认值。
    fn new(content: Vec<crate::session::MessageBlock>) -> Self;
}

impl MessagePayloadExt for MessagePayload {
    fn new(content: Vec<crate::session::MessageBlock>) -> Self {
        Self {
            content,
            ..Self::default()
        }
    }
}

/// 转录里的 token 用量与上下文用量之间的换算。
pub trait UsagePayloadExt: Sized {
    /// 由一次模型响应的用量构造转录里的用量。
    fn from_usage(usage: NormalizedTokenUsage) -> Self;

    /// 转回一次模型响应的用量。
    fn into_usage(self) -> NormalizedTokenUsage;
}

impl UsagePayloadExt for UsagePayload {
    fn from_usage(usage: NormalizedTokenUsage) -> Self {
        Self {
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            cache_creation_input_tokens: usage.cache_creation_input_tokens,
            cache_read_input_tokens: usage.cache_read_input_tokens,
        }
    }

    fn into_usage(self) -> NormalizedTokenUsage {
        NormalizedTokenUsage {
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            cache_creation_input_tokens: self.cache_creation_input_tokens,
            cache_read_input_tokens: self.cache_read_input_tokens,
        }
    }
}

/// 片段类型在接口协议里的取值。
pub trait PartKindExt {
    /// 片段类型在接口协议里的取值。
    fn as_str(&self) -> &'static str;
}

impl PartKindExt for PartKind {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Subtask => "subtask",
            Self::Reasoning => "reasoning",
            Self::File => "file",
            Self::Tool => "tool",
            Self::StepStart => "step-start",
            Self::StepFinish => "step-finish",
            Self::Snapshot => "snapshot",
            Self::Patch => "patch",
            Self::Agent => "agent",
            Self::Retry => "retry",
            Self::Compaction => "compaction",
        }
    }
}

/// 构造调用方提供的 user、assistant、tool 消息条目。
pub trait ConversationEntryInputExt: Sized {
    /// 用链信息、扩展元数据和消息内容构造条目，其余字段取默认值。
    fn new(chain: ChainEntryInput, meta: BTreeMap<String, Value>, message: MessagePayload) -> Self;
}

impl ConversationEntryInputExt for ConversationEntryInput {
    fn new(chain: ChainEntryInput, meta: BTreeMap<String, Value>, message: MessagePayload) -> Self {
        Self {
            chain,
            meta,
            flags: MessageFlags::default(),
            message,
            source_tool_assistant_uuid: None,
        }
    }
}

/// 构造操作条目：对消息视图的一次编辑。
pub trait OperationEntryInputExt: Sized {
    /// 用链信息、操作种类和操作载荷构造条目。
    fn new(
        chain: ChainEntryInput,
        kind: OperationKind,
        from: Option<String>,
        to: Option<String>,
        anchor: Option<String>,
        with: Vec<Value>,
    ) -> Self;
}

impl OperationEntryInputExt for OperationEntryInput {
    fn new(
        chain: ChainEntryInput,
        kind: OperationKind,
        from: Option<String>,
        to: Option<String>,
        anchor: Option<String>,
        with: Vec<Value>,
    ) -> Self {
        Self {
            chain,
            subtype: kind,
            from,
            to,
            anchor,
            with,
        }
    }
}

/// 构造调用方提供的 system 消息条目。
pub trait SystemEntryInputExt: Sized {
    /// 用链信息、扩展元数据和消息内容构造条目，其余字段取默认值。
    fn new(
        chain: ChainEntryInput,
        meta: BTreeMap<String, Value>,
        message: Option<MessagePayload>,
    ) -> Self;
}

impl SystemEntryInputExt for SystemEntryInput {
    fn new(
        chain: ChainEntryInput,
        meta: BTreeMap<String, Value>,
        message: Option<MessagePayload>,
    ) -> Self {
        Self {
            chain,
            meta,
            flags: MessageFlags::default(),
            message,
            source_tool_assistant_uuid: None,
        }
    }
}

/// 构造调用方提供的 attachment 和 extension 消息条目。
pub trait ProviderEntryInputExt: Sized {
    /// 用链信息、扩展元数据、提供方类型和元数据构造条目；条目不出现在界面上。
    fn new(
        chain: ChainEntryInput,
        meta: BTreeMap<String, Value>,
        subtype: String,
        content: Value,
    ) -> Self;
}

impl ProviderEntryInputExt for ProviderEntryInput {
    fn new(
        chain: ChainEntryInput,
        meta: BTreeMap<String, Value>,
        subtype: String,
        content: Value,
    ) -> Self {
        Self {
            chain,
            meta,
            subtype,
            content,
            part_kind: None,
        }
    }
}

/// 构造调用方提供的 init 条目。父子关系类型见 `ParentType`；调用方没有记录时传 `None`。
pub trait SessionInitEntryInputExt: Sized {
    /// 用链信息、权限模式、工作区、父会话和父子关系类型构造 init 条目。
    fn new(
        chain: ChainEntryInput,
        permission_mode: Option<String>,
        workspace_id: Option<String>,
        parent_session_id: Option<String>,
        parent_type: Option<ParentType>,
    ) -> Self;
}

impl SessionInitEntryInputExt for SessionInitEntryInput {
    fn new(
        chain: ChainEntryInput,
        permission_mode: Option<String>,
        workspace_id: Option<String>,
        parent_session_id: Option<String>,
        parent_type: Option<ParentType>,
    ) -> Self {
        Self {
            chain,
            permission_mode,
            workspace_id,
            parent_session_id,
            parent_type,
        }
    }
}
