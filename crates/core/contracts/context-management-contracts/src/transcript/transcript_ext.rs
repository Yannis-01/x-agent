//! 构造和读取转录条目的方法。契约仓只定义数据结构，这些方法在 Core 这边实现；
//! 使用方把需要的 trait 引入作用域后，按 `EntryType::from_disk(..)` 的形式调用。

use std::collections::BTreeMap;

use serde_json::Value;

use crate::context::context_token_meter::NormalizedTokenUsage;
use crate::session::{MessageBlock, MessageId, ParentType};
use crate::transcript::transcript::{
    AssistantEntryInput, AssistantMessage, ChainEntryInput, EntryType, MessageFlags, MessagePart,
    OperationEntryInput, OperationKind, PartKind, ProviderEntryInput, ProviderMessage,
    SessionInitEntryInput, SystemEntryInput, SystemMessage, UsagePayload, UserContent,
    UserEntryInput, UserMessage,
};

/// 元数据事实附件条目的 `subtype` 前缀；后缀为元数据字段名。
pub const METADATA_CHANGE_SUBTYPE_PREFIX: &str = "metadata-change/";

/// 元数据事实附件条目的 `subtype`：`metadata-change/{name}`。
pub fn metadata_change_subtype(name: &str) -> String {
    format!("{METADATA_CHANGE_SUBTYPE_PREFIX}{name}")
}

/// 是否为元数据事实附件条目的 `subtype`：前缀正确且字段名非空。
pub fn is_metadata_change_subtype(subtype: &str) -> bool {
    subtype
        .strip_prefix(METADATA_CHANGE_SUBTYPE_PREFIX)
        .is_some_and(|name| !name.is_empty())
}

// 普通条目只在这里声明一次磁盘标签；读写两侧使用同一份映射。
// 消息角色和 system 边界有二级判别，单独处理，避免把不同语义塞进普通条目表。
macro_rules! entry_disk_tags {
    ($($variant:ident => $tag:literal),+ $(,)?) => {
        impl EntryTypeExt for EntryType {
            /// 磁盘判别：(type, subtype?) → 条目类别；未知 type 返回 None。
            fn from_disk(disk_type: &str, subtype: Option<&str>) -> Option<Self> {
                match (disk_type, subtype) {
                    ("attachment", Some(subtype)) if is_metadata_change_subtype(subtype) => {
                        Some(Self::MetadataChanged)
                    }
                    // 旧 `system/metadata_changed` 形态不再兼容。
                    ("system", Some("metadata_changed")) => None,
                    ("system", Some("revert_boundary")) => Some(Self::RevertBoundary),
                    ("system", Some("compact_boundary")) => Some(Self::CompactBoundary),
                    ("system", Some("init")) => Some(Self::SessionInit),
                    ("user" | "assistant" | "system" | "attachment" | "extension", _) => {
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
                    // 元数据事实的 subtype 携带字段名，落盘形态由写入方生成。
                    Self::MetadataChanged => None,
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

/// 会话内容块 → 转录内容块。
pub trait MessagePartExt {
    /// 转成转录里的内容块（`type` 判别）。
    fn to_part(&self) -> MessagePart;
}

impl MessagePartExt for MessageBlock {
    fn to_part(&self) -> MessagePart {
        match self {
            MessageBlock::Text { text } => MessagePart::Text { text: text.clone() },
            MessageBlock::Thinking { thinking } => MessagePart::Thinking {
                thinking: thinking.clone(),
            },
            MessageBlock::ToolUse { id, name, input } => MessagePart::ToolUse {
                id: id.as_str().to_owned(),
                name: name.clone(),
                input: input.clone(),
            },
            MessageBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
            } => MessagePart::ToolResult {
                tool_use_id: tool_use_id.as_str().to_owned(),
                content: content.clone(),
                is_error: *is_error,
            },
            MessageBlock::Image { value } => MessagePart::Image {
                value: value.clone(),
            },
            MessageBlock::Document { value } => MessagePart::Document {
                value: value.clone(),
            },
        }
    }
}

/// 用户消息内容：只有一个文本块时写成字符串，其余写成内容块数组。
pub trait UserContentExt: Sized {
    /// 由会话内容块构造用户消息内容。
    fn from_blocks(blocks: &[MessageBlock]) -> Self;
}

impl UserContentExt for UserContent {
    fn from_blocks(blocks: &[MessageBlock]) -> Self {
        match blocks {
            [MessageBlock::Text { text }] => Self::Text(text.clone()),
            other => Self::Parts(other.iter().map(MessagePartExt::to_part).collect()),
        }
    }
}

/// 由会话内容块构造用户消息。
pub trait UserMessageExt: Sized {
    /// 用消息标识、内容块和合成标记构造用户消息。
    fn from_blocks(id: MessageId, blocks: &[MessageBlock], synthesized: bool) -> Self;
}

impl UserMessageExt for UserMessage {
    fn from_blocks(id: MessageId, blocks: &[MessageBlock], synthesized: bool) -> Self {
        Self {
            id,
            role: "user".to_owned(),
            content: UserContent::from_blocks(blocks),
            synthesized,
            metadata: None,
        }
    }
}

/// 由会话内容块构造 system 消息。
pub trait SystemMessageExt: Sized {
    /// 用消息标识与内容块构造 system 消息。
    fn from_blocks(id: MessageId, blocks: &[MessageBlock], synthesized: bool) -> Self;
}

impl SystemMessageExt for SystemMessage {
    fn from_blocks(id: MessageId, blocks: &[MessageBlock], synthesized: bool) -> Self {
        Self {
            id,
            content: blocks.iter().map(MessagePartExt::to_part).collect(),
            synthesized,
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

/// 构造调用方提供的 user 消息条目。
pub trait UserEntryInputExt: Sized {
    /// 用链信息、扩展元数据、消息与用户提示标记构造条目。
    fn new(
        chain: ChainEntryInput,
        meta: BTreeMap<String, Value>,
        message: UserMessage,
        is_user_prompt: bool,
    ) -> Self;
}

impl UserEntryInputExt for UserEntryInput {
    fn new(
        chain: ChainEntryInput,
        meta: BTreeMap<String, Value>,
        message: UserMessage,
        is_user_prompt: bool,
    ) -> Self {
        Self {
            chain,
            meta,
            flags: MessageFlags::default(),
            message,
            is_user_prompt,
        }
    }
}

/// 构造调用方提供的 assistant 消息条目。
pub trait AssistantEntryInputExt: Sized {
    /// 用链信息与助手消息构造条目。
    fn new(chain: ChainEntryInput, message: AssistantMessage) -> Self;
}

impl AssistantEntryInputExt for AssistantEntryInput {
    fn new(chain: ChainEntryInput, message: AssistantMessage) -> Self {
        Self { chain, message }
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
        message: Option<SystemMessage>,
    ) -> Self;
}

impl SystemEntryInputExt for SystemEntryInput {
    fn new(
        chain: ChainEntryInput,
        meta: BTreeMap<String, Value>,
        message: Option<SystemMessage>,
    ) -> Self {
        Self {
            chain,
            meta,
            flags: MessageFlags::default(),
            message,
        }
    }
}

/// 构造调用方提供的 attachment 和 extension 消息条目。
pub trait ProviderEntryInputExt: Sized {
    /// 用链信息、扩展元数据与内层消息构造条目；条目不出现在界面上。
    fn new(chain: ChainEntryInput, meta: BTreeMap<String, Value>, message: ProviderMessage)
    -> Self;
}

impl ProviderEntryInputExt for ProviderEntryInput {
    fn new(
        chain: ChainEntryInput,
        meta: BTreeMap<String, Value>,
        message: ProviderMessage,
    ) -> Self {
        Self {
            chain,
            meta,
            message,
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
