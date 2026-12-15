//! `session` 插件的消息编解码：`Message` 与转录条目之间的互转、init 条目、盘上条目的投影恢复，
//! 以及导出用的文本渲染。

use context_management_contracts::session::MessageExt;
use context_management_contracts::transcript::{
    OperationEntryInputExt, ProviderEntryInputExt, SessionInitEntryInputExt, SystemEntryInputExt,
    UsagePayloadExt,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use context_management_contracts::context::context_token_meter::PermissionMode;
use context_management_contracts::session::{
    AttachmentMessage, BoundaryMessage, ConversationMessage, Message, MessageBlock, MessageHead,
    MessageId, ParentType, PartKind,
};
use context_management_contracts::transcript::transcript::{
    AssistantEntryInput, AssistantMessage, ChainEntryInput, EntryInput, EntryValue, MessageFlags,
    MessagePart, OperationEntryInput, OperationKind, ProviderEntryInput, SessionInitEntryInput,
    SystemEntryInput, SystemMessage, TranscriptMessageInput, UsagePayload, UserContent,
    UserEntryInput, UserMessage,
};
use core_contracts::{SessionId, WorkspaceId};
use serde_json::{Value, json};

use crate::codeagent::session::ids::APP_VERSION;

/// init 条目顶层 `subtype` 的取值。
pub const INIT_SUBTYPE: &str = "init";
/// 压缩边界条目顶层 `subtype` 的取值。
pub const COMPACT_BOUNDARY_SUBTYPE: &str = "compact_boundary";
/// 回退边界条目顶层 `subtype` 的取值。
pub const REVERT_BOUNDARY_SUBTYPE: &str = "revert_boundary";
/// 斜杠命令消息的 `subtype`。
pub const COMMAND_SUBTYPE: &str = "command";
/// hook 结果消息的 `subtype`。
pub const HOOK_RESULT_SUBTYPE: &str = "hook_result";

/// 占位标题前缀：`trim()` 后为空或以任一前缀开头的标题在标题回退链中被跳过。
pub const PLACEHOLDER_TITLE_PREFIXES: [&str; 5] = [
    "TUI session:",
    "TUI:",
    "opentui:",
    "New session",
    "untitled:",
];

/// 本插件写入转录链式条目的 `user_type`。
const USER_TYPE: &str = "external";

/// 条目类别的判别字段。
const TYPE: &str = "type";
/// 子类别的判别字段：system 条目用它区分边界、init 和普通系统消息，会话消息用它记录来源细分。
const SUBTYPE: &str = "subtype";
/// 静音标记的顶层字段：落盘只写 `true`，缺省即「不静音」。
const MUTE: &str = "isMute";
/// [`MUTE`] 的蛇形写法：外部转录可能这样写，读取时一并识别。
const MUTE_SNAKE: &str = "is_mute";
/// 附件和扩展条目的元数据字段。
const CONTENT: &str = "content";
/// 附件和扩展条目的界面片段类型字段。
const PART_KIND: &str = "partKind";
/// 附件和扩展条目的消息标识字段。
const MESSAGE_ID: &str = "messageId";
const IS_USER_PROMPT: &str = "isUserPrompt";

/// 从 init 条目恢复的会话上下文。
#[derive(Debug, Clone)]
pub struct InitInfo {
    /// 会话工作目录。
    pub cwd: PathBuf,
    /// 权限模式；缺失或无法识别时为 `None`。
    pub permission_mode: Option<PermissionMode>,
    /// 工作区 ID。
    pub workspace_id: Option<WorkspaceId>,
    /// 父会话 ID。
    pub parent_session_id: Option<SessionId>,
    /// 父子关系类型；旧数据缺 `parentType` 时为 `None`（按「自己的主文件」处理）。
    pub parent_type: Option<ParentType>,
    /// 创建该会话的应用版本。
    pub version: Option<String>,
}

/// 盘上转录条目在会话视图中的投影。
#[derive(Debug, Clone)]
pub enum Projected {
    /// init 条目。
    Init(InitInfo),
    /// 可进入会话视图的消息。
    Message(Message),
    /// 边界、元数据等不进入会话视图的条目。
    Other,
}

/// 构造会话的 init 条目：`type=system`、`subtype=init`，工作目录和应用版本写在链信息里；
/// `uuid` 留空由转录层分配。
pub fn init_entry(
    _session_id: &SessionId,
    cwd: &Path,
    permission_mode: PermissionMode,
    workspace_id: Option<&WorkspaceId>,
    parent: Option<&SessionId>,
    parent_type: Option<ParentType>,
    timestamp: &str,
) -> EntryInput {
    let chain = chain_input(None, timestamp, cwd);
    EntryInput::SessionInit(SessionInitEntryInput::new(
        chain,
        Some(permission_mode_name(permission_mode).to_owned()),
        workspace_id.map(|id| id.to_string()),
        parent.map(|id| id.to_string()),
        parent_type,
    ))
}

/// 把 `Message` 编码为转录条目。
///
/// 新记录使用消息协议形态。读取时由 [`project`] 兼容此前的落盘形态。
pub fn message_entry(message: &Message, cwd: &Path) -> TranscriptMessageInput {
    let head = message.head();
    let chain = chain_input(Some(head.uuid.clone()), &head.timestamp, cwd);
    let mut meta = head.meta.clone();
    // 静音标记落为条目顶层 `isMute`：只写 `true`，非静音不写该键，既有转录因此逐字不变。先清掉
    // meta 里可能残留的同名字段，让「顶层出现 `isMute` 当且仅当消息静音」成为唯一事实源。
    meta.remove(MUTE);
    meta.remove(MUTE_SNAKE);
    if head.is_mute {
        meta.insert(MUTE.to_owned(), Value::Bool(true));
    }
    match message {
        Message::CompactBoundary(_) => {
            meta.insert(SUBTYPE.to_owned(), json!(COMPACT_BOUNDARY_SUBTYPE));
            TranscriptMessageInput::System(SystemEntryInput::new(
                chain,
                meta,
                Some(boundary_payload(head)),
            ))
        }
        Message::RevertBoundary(_) => {
            meta.insert(SUBTYPE.to_owned(), json!(REVERT_BOUNDARY_SUBTYPE));
            TranscriptMessageInput::System(SystemEntryInput::new(
                chain,
                meta,
                Some(boundary_payload(head)),
            ))
        }
        Message::Attachment(body) | Message::Extension(body) => {
            // 消息标识随条目落盘：恢复时沿用，不按位置重新编号，客户端持有的标识不会指向别的消息。
            let entry = provider_entry(chain, meta, body);
            if matches!(message, Message::Attachment(_)) {
                TranscriptMessageInput::Attachment(entry)
            } else {
                TranscriptMessageInput::Extension(entry)
            }
        }
        Message::System(body) => {
            // 来源细分写在条目顶层的 `subtype`；init、边界和操作条目的 `subtype` 是保留值。
            if let Some(subtype) = body
                .subtype
                .as_deref()
                .filter(|subtype| !is_reserved_subtype(subtype))
            {
                meta.insert(SUBTYPE.to_owned(), json!(subtype));
            }
            let payload = SystemMessage {
                id: head.id.clone(),
                content: body.content.iter().map(message_part).collect(),
                synthesized: body.synthesized,
            };
            TranscriptMessageInput::System(SystemEntryInput::new(chain, meta, Some(payload)))
        }
        Message::User(body) | Message::Tool(body) => {
            copy_subtype(&mut meta, body);
            let is_prompt = meta
                .remove(IS_USER_PROMPT)
                .and_then(|value| value.as_bool());
            let tool = matches!(message, Message::Tool(_));
            let content = match body.content.as_slice() {
                [MessageBlock::Text { text }] if !tool => UserContent::Text(text.clone()),
                blocks => UserContent::Parts(blocks.iter().map(message_part).collect()),
            };
            if tool && !is_tool_result(&body.content) {
                meta.insert("codeagentMessageKind".to_owned(), json!("tool"));
            }
            TranscriptMessageInput::User(UserEntryInput {
                chain,
                meta,
                flags: MessageFlags::default(),
                is_user_prompt: !tool && is_prompt == Some(true),
                message: UserMessage {
                    id: head.id.clone(),
                    role: "user".to_owned(),
                    content,
                    synthesized: body.synthesized,
                    metadata: None,
                },
            })
        }
        Message::Assistant(body) => {
            copy_subtype(&mut meta, body);
            TranscriptMessageInput::Assistant(AssistantEntryInput {
                chain,
                message: AssistantMessage {
                    id: head.id.clone(),
                    kind: "message".to_owned(),
                    role: "assistant".to_owned(),
                    content: body.content.iter().map(message_part).collect(),
                    provider_id: optional_text(meta.get("providerId")),
                    model_id: optional_text(meta.get("modelId")),
                    metadata: (!meta.is_empty()).then_some(meta),
                    usage: body.usage.map(UsagePayloadExt::from_usage),
                    is_api_error: body.is_api_error,
                    stop_reason: body.stop_reason.clone(),
                    model_response_id: body.model_response_id.clone(),
                    synthesized: body.synthesized,
                },
            })
        }
    }
}

/// 边界的转录内容：只带消息标识，内容为空。
fn boundary_payload(head: &MessageHead) -> SystemMessage {
    SystemMessage {
        id: head.id.clone(),
        content: Vec::new(),
        synthesized: false,
    }
}

fn message_part(block: &MessageBlock) -> MessagePart {
    match block {
        MessageBlock::Text { text } => MessagePart::Text { text: text.clone() },
        MessageBlock::Thinking { thinking } => MessagePart::Thinking {
            thinking: thinking.clone(),
        },
        MessageBlock::ToolUse { id, name, input } => MessagePart::ToolUse {
            id: id.to_string(),
            name: name.clone(),
            input: input.clone(),
        },
        MessageBlock::ToolResult {
            tool_use_id,
            content,
            is_error,
        } => MessagePart::ToolResult {
            tool_use_id: tool_use_id.to_string(),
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

fn copy_subtype(meta: &mut BTreeMap<String, Value>, body: &ConversationMessage) {
    if let Some(subtype) = &body.subtype {
        meta.insert(SUBTYPE.to_owned(), json!(subtype));
    }
}

fn is_tool_result(blocks: &[MessageBlock]) -> bool {
    !blocks.is_empty()
        && blocks
            .iter()
            .all(|block| matches!(block, MessageBlock::ToolResult { .. }))
}

/// 操作条目：`type=operation`，顶层 `subtype` 是操作种类。
///
/// 操作在内存里覆盖完整区间；落盘时按 `is_persist` 收拢成持久化区间：`from`/`to`/`anchor`
/// 取持久化消息的 uuid，`with` 只放持久化的新消息。区间内没有持久化消息、替换的新消息也都
/// 不持久化时，调用方不写该条目——等价于这次操作的 `is_persist` 为 `false`。
pub(super) fn op_entry(
    kind: OperationKind,
    from: Option<String>,
    to: Option<String>,
    anchor: Option<String>,
    with: Vec<Value>,
    cwd: &Path,
    timestamp: &str,
) -> EntryInput {
    let chain = chain_input(None, timestamp, cwd);
    EntryInput::TranscriptMessage(Box::new(TranscriptMessageInput::Operation(
        OperationEntryInput::new(chain, kind, from, to, anchor, with),
    )))
}

/// 把盘上条目投影为会话视图元素。
///
/// - `type=system` 且 `subtype=init`，或旧文件的 init 记录（见 [`is_legacy_init`]）→ [`Projected::Init`]；
/// - `type=user|assistant|tool|system`：带 `message` 时 → [`Projected::Message`]，其中 `system` 加边界
///   `subtype` 的条目还原为边界消息；没有 `message` → [`Projected::Other`]；
/// - `type=attachment|extension`：带顶层 `subtype` 和 `content` 时 → [`Projected::Message`]，否则
///   [`Projected::Other`]；
/// - 其余 → [`Projected::Other`]。
///
/// `uuid`、`timestamp` 取条目顶层（缺失为空串）；`message` 里缺失的字段取默认值，无法识别的内容块
/// 被跳过。
pub fn project(entry: &EntryValue) -> Projected {
    let kind = entry.get(TYPE).and_then(Value::as_str);
    let subtype = entry.get(SUBTYPE).and_then(Value::as_str);
    match (kind, subtype) {
        (Some("system"), Some(INIT_SUBTYPE)) => Projected::Init(init_info(entry)),
        (Some("system"), _) if is_legacy_init(entry) => {
            Projected::Init(init_info(entry.get("message").unwrap_or(entry)))
        }
        (Some("system" | "user" | "assistant" | "tool"), _) => {
            conversation_from_disk(entry, kind.unwrap_or_default())
                .map_or(Projected::Other, Projected::Message)
        }
        (Some("attachment"), _) => {
            provider_from_disk(entry, false).map_or(Projected::Other, Projected::Message)
        }
        (Some("extension"), _) => {
            provider_from_disk(entry, true).map_or(Projected::Other, Projected::Message)
        }
        _ => Projected::Other,
    }
}

/// 旧文件的 init 记录：`type=system`、`isMeta=true`，没有顶层 `subtype`，会话上下文在 `message` 里。
pub fn is_legacy_init(entry: &EntryValue) -> bool {
    entry.get("isMeta").and_then(Value::as_bool) == Some(true)
        && entry
            .get("message")
            .and_then(|message| message.get(SUBTYPE))
            .and_then(Value::as_str)
            == Some(INIT_SUBTYPE)
}

/// `subtype` 的保留值：init、两个边界和 v2 操作条目。普通系统消息的来源细分不使用它们。
fn is_reserved_subtype(subtype: &str) -> bool {
    matches!(
        subtype,
        INIT_SUBTYPE | COMPACT_BOUNDARY_SUBTYPE | REVERT_BOUNDARY_SUBTYPE
    ) || subtype == crate::codeagent::transcript_jsonl::OP_SUBTYPE
}

/// init 条目 → 会话上下文；`cwd` 缺失时为空路径。
fn init_info(entry: &Value) -> InitInfo {
    InitInfo {
        cwd: PathBuf::from(text_or_empty(entry.get("cwd"))),
        permission_mode: entry
            .get("permissionMode")
            .and_then(Value::as_str)
            .and_then(parse_permission_mode),
        workspace_id: optional_text(entry.get("workspaceId")).map(WorkspaceId::from),
        parent_session_id: optional_text(entry.get("parentSessionId")).map(SessionId::from),
        parent_type: entry
            .get("parentType")
            .and_then(Value::as_str)
            .and_then(parse_parent_type),
        version: optional_text(entry.get("version")),
    }
}

/// 解析 init 条目的 `parentType`；未知取值按「未记录」处理，不猜形态。
fn parse_parent_type(name: &str) -> Option<ParentType> {
    match name {
        "root" => Some(ParentType::Root),
        "fork_root" => Some(ParentType::ForkRoot),
        "parent" => Some(ParentType::Parent),
        _ => None,
    }
}

/// 会话消息条目 → 会话消息。
fn conversation_from_disk(entry: &EntryValue, kind: &str) -> Option<Message> {
    // 与其余消息一样要求带 `message`：转录层自己的链边界（不带信封）不是会话消息。
    let message = entry.get("message")?;
    if kind == "system" {
        match entry.get(SUBTYPE).and_then(Value::as_str) {
            Some(COMPACT_BOUNDARY_SUBTYPE) => {
                return Some(Message::CompactBoundary(BoundaryMessage {
                    head: restored_head(entry, MessageId(text_or_empty(message.get("id")))),
                }));
            }
            Some(REVERT_BOUNDARY_SUBTYPE) => {
                return Some(Message::RevertBoundary(BoundaryMessage {
                    head: restored_head(entry, MessageId(text_or_empty(message.get("id")))),
                }));
            }
            _ => {}
        }
    }
    let body = ConversationMessage {
        head: restored_head(entry, MessageId(text_or_empty(message.get("id")))),
        // 来源细分：user、assistant、tool 只认 `command` 和 `hook_result`，system 消息带任意非保留值。
        subtype: match entry_metadata_field(entry, SUBTYPE).and_then(Value::as_str) {
            Some(subtype @ (COMMAND_SUBTYPE | HOOK_RESULT_SUBTYPE)) => Some(subtype.to_owned()),
            Some(subtype) if kind == "system" && !is_reserved_subtype(subtype) => {
                Some(subtype.to_owned())
            }
            _ => None,
        },
        content: parse_blocks(message.get("content")),
        model_response_id: optional_text(message.get("modelResponseId")),
        usage: message
            .get("usage")
            .and_then(read_usage)
            .map(UsagePayloadExt::into_usage),
        synthesized: message
            .get("synthesized")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        is_api_error: message
            .get("isApiError")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        stop_reason: optional_text(message.get("stopReason")),
    };
    Some(match kind {
        "user"
            if entry.get("codeagentMessageKind").and_then(Value::as_str) == Some("tool")
                || (entry.get(IS_USER_PROMPT).and_then(Value::as_bool) != Some(true)
                    && is_tool_result(&body.content)) =>
        {
            Message::Tool(body)
        }
        "user" => Message::User(body),
        "assistant" => Message::Assistant(body),
        "tool" => Message::Tool(body),
        _ => Message::System(body),
    })
}

fn read_usage(value: &Value) -> Option<UsagePayload> {
    if let Ok(usage) = serde_json::from_value(value.clone()) {
        return Some(usage);
    }
    // Historical records encoded the token counters in camel case.
    Some(UsagePayload {
        input_tokens: value.get("inputTokens")?.as_u64()?,
        output_tokens: value.get("outputTokens")?.as_u64()?,
        cache_creation_input_tokens: value.get("cacheCreationInputTokens")?.as_u64()?,
        cache_read_input_tokens: value.get("cacheReadInputTokens")?.as_u64()?,
    })
}

/// 附件或扩展消息 → 条目；界面片段类型随条目落盘。
fn provider_entry(
    chain: ChainEntryInput,
    meta: BTreeMap<String, Value>,
    body: &AttachmentMessage,
) -> ProviderEntryInput {
    let mut entry =
        ProviderEntryInput::new(chain, meta, body.subtype.clone(), body.content.clone());
    entry.message.part_kind = body.part_kind;
    entry.message.message_id = Some(body.head.id.0.clone());
    entry
}

/// 从消息信封或历史的顶层载荷恢复附件和扩展。
fn provider_from_disk(entry: &EntryValue, extension: bool) -> Option<Message> {
    let (payload, subtype_key) = match entry.get("message") {
        Some(message) if message.is_object() => (message, TYPE),
        _ => (entry, SUBTYPE),
    };
    let body = AttachmentMessage {
        head: restored_head(entry, MessageId(text_or_empty(payload.get(MESSAGE_ID)))),
        subtype: payload.get(subtype_key)?.as_str()?.to_owned(),
        content: payload.get(CONTENT)?.clone(),
        part_kind: payload
            .get(PART_KIND)
            .and_then(|kind| serde_json::from_value::<PartKind>(kind.clone()).ok()),
    };
    Some(if extension {
        Message::Extension(body)
    } else {
        Message::Attachment(body)
    })
}

/// 还原消息头：`uuid`、`timestamp` 取条目顶层，落盘的消息一定持久化；静音标记按条目顶层 `isMute`
/// 还原（兼容蛇形 `is_mute`），缺省为非静音。
fn restored_head(entry: &EntryValue, id: MessageId) -> MessageHead {
    MessageHead {
        id,
        uuid: text_or_empty(entry.get("uuid")),
        timestamp: text_or_empty(entry.get("timestamp")),
        is_persist: true,
        is_mute: entry_is_mute(entry),
        meta: message_meta(entry),
    }
}

/// 条目顶层的静音标记：`isMute`（本仓写入形态）优先，兼容蛇形 `is_mute`，缺省为非静音。
///
/// 该字段属于结构字段（见 [`message_meta`] 的 `STRUCTURAL`），不会被收进消息头的扩展元数据。
fn entry_is_mute(entry: &EntryValue) -> bool {
    entry_metadata_field(entry, MUTE)
        .or_else(|| entry_metadata_field(entry, MUTE_SNAKE))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

pub(super) fn entry_metadata_field<'a>(entry: &'a Value, key: &str) -> Option<&'a Value> {
    entry
        .get(key)
        .or_else(|| entry.get("message")?.get("metadata")?.get(key))
}

/// 把转录条目顶层的非结构字段收回消息头的扩展元数据：链信息、类别标签、消息体和 init 记录的
/// 身份字段之外的字段都是元数据，值为 `null` 的字段不算。
fn message_meta(entry: &Value) -> BTreeMap<String, Value> {
    /// 条目的结构字段。
    const STRUCTURAL: &[&str] = &[
        "type",
        "subtype",
        "uuid",
        "parentUuid",
        "logicalParentUuid",
        "timestamp",
        "isSidechain",
        MUTE,
        MUTE_SNAKE,
        "cwd",
        "userType",
        "version",
        "_codeagentRevision",
        "session_id",
        "sessionId",
        "message",
        "content",
        "partKind",
        "messageId",
        "sourceToolAssistantUuid",
        "permissionMode",
        "workspaceId",
        "parentSessionId",
        "codeagentMessageKind",
    ];
    let message_meta = entry
        .get("message")
        .and_then(|message| message.get("metadata"));
    message_meta
        .and_then(Value::as_object)
        .into_iter()
        .chain(entry.as_object())
        .flat_map(|fields| fields.iter())
        .filter(|(key, value)| !value.is_null() && !STRUCTURAL.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

/// 权限模式在转录中的名称。
pub fn permission_mode_name(mode: PermissionMode) -> &'static str {
    context_management_contracts::permission_mode_name(mode)
}

/// [`permission_mode_name`] 的逆映射；无法识别的名称返回 `None`。
pub fn parse_permission_mode(name: &str) -> Option<PermissionMode> {
    context_management_contracts::parse_permission_mode(name)
}

/// 标题是否为占位标题：`trim()` 后为空，或以 [`PLACEHOLDER_TITLE_PREFIXES`] 任一前缀开头。
pub fn is_placeholder_title(title: &str) -> bool {
    let title = title.trim();
    title.is_empty()
        || PLACEHOLDER_TITLE_PREFIXES
            .iter()
            .any(|prefix| title.starts_with(prefix))
}

/// 导出用的消息文本：首行 `## [{timestamp}] {type} ({id})`，其后每块一行；每行以 `\n` 结尾。
pub fn render_message(message: &Message) -> String {
    let head = message.head();
    let mut out = format!(
        "## [{}] {} ({})\n",
        head.timestamp,
        type_name(message),
        head.id.0
    );
    match message {
        Message::Attachment(body) | Message::Extension(body) => {
            out.push_str(&format!(
                "[{} {}] {}\n",
                type_name(message),
                body.subtype,
                body.content
            ));
        }
        _ => {}
    }
    for block in message.blocks() {
        let line = match block {
            MessageBlock::Text { text: body } => format!("{body}\n"),
            MessageBlock::Thinking { thinking } => format!("[thinking] {thinking}\n"),
            MessageBlock::ToolUse { name, input, .. } => format!("→ {name} {input}\n"),
            MessageBlock::ToolResult {
                content, is_error, ..
            } => {
                let error = if *is_error { " (error)" } else { "" };
                format!("← {content}{error}\n")
            }
            MessageBlock::Image { value } => format!("[image] {value}\n"),
            MessageBlock::Document { value } => format!("[document] {value}\n"),
        };
        out.push_str(&line);
    }
    out
}

/// 消息类型的名称，与转录条目顶层的 `type` 一致；两个边界按 `system` 输出。
fn type_name(message: &Message) -> &'static str {
    match message {
        Message::System(_) | Message::CompactBoundary(_) | Message::RevertBoundary(_) => "system",
        Message::User(_) => "user",
        Message::Assistant(_) => "assistant",
        Message::Tool(_) => "tool",
        Message::Attachment(_) => "attachment",
        Message::Extension(_) => "extension",
    }
}

/// 链式条目的写入戳：`uuid` 可由调用方提供，`user_type` 与 `version` 取本插件约定值。
pub(super) fn chain_input(uuid: Option<String>, timestamp: &str, cwd: &Path) -> ChainEntryInput {
    ChainEntryInput {
        uuid,
        timestamp: timestamp.to_owned(),
        is_sidechain: false,
        cwd: cwd.to_string_lossy().into_owned(),
        user_type: USER_TYPE.into(),
        version: APP_VERSION.into(),
    }
}

/// 内容块对外的 JSON 形状，判别字段是 `type`。转录与对外通知共用，避免两处各自拼装出现字段漂移
/// （思考块的内容字段是 `thinking`，正文是 `text`）。
pub fn block_value(block: &MessageBlock) -> Value {
    match block {
        MessageBlock::Text { text } => json!({"type": "text", "text": text}),
        MessageBlock::Thinking { thinking } => {
            json!({"type": "thinking", "thinking": thinking})
        }
        MessageBlock::ToolUse { id, name, input } => {
            json!({"type": "tool_use", "id": id, "name": name, "input": input})
        }
        MessageBlock::ToolResult {
            tool_use_id,
            content,
            is_error,
        } => json!({
            "type": "tool_result",
            "tool_use_id": tool_use_id,
            "content": content,
            "is_error": is_error,
        }),
        MessageBlock::Image { value } => typed_value("image", value),
        MessageBlock::Document { value } => typed_value("document", value),
    }
}

/// `{"type": kind, "value": value}` 形态的块。
fn typed_value(kind: &str, value: &Value) -> Value {
    json!({"type": kind, "value": value})
}

/// 解析 `message.content`：数组按 `part_type` 逐块解析，无法识别的块跳过；纯字符串视为单个文本块；
/// 其余形态为空。
fn parse_blocks(content: Option<&Value>) -> Vec<MessageBlock> {
    match content {
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter_map(|block| serde_json::from_value::<MessageBlock>(with_block_tag(block)).ok())
            .collect(),
        Some(Value::String(text)) => vec![MessageBlock::Text { text: text.clone() }],
        _ => Vec::new(),
    }
}

/// 旧文件的内容块以 `type` 判别：没有 `part_type` 而带 `type` 时，把判别字段换成 `part_type`。
/// 新文件的内容块原样返回。
pub fn with_block_tag(block: &Value) -> Value {
    if block.get("part_type").is_some() {
        return block.clone();
    }
    let Some(kind) = block.get(TYPE) else {
        return block.clone();
    };
    let Some(mut fields) = block.as_object().cloned() else {
        return block.clone();
    };
    fields.remove(TYPE);
    fields.insert("part_type".to_owned(), kind.clone());
    Value::Object(fields)
}

fn optional_text(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).map(str::to_owned)
}

fn text_or_empty(value: Option<&Value>) -> String {
    value.and_then(Value::as_str).unwrap_or_default().to_owned()
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session/codec/tests.rs"]
mod tests;
