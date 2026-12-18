//! `session` 插件的消息编解码：`Message` 与转录条目之间的互转、init 条目、盘上条目的投影恢复，
//! 以及导出用的文本渲染。

use context_management_contracts::session::MessageExt;
use context_management_contracts::transcript::{
    AssistantEntryInputExt, MessagePartExt, OperationEntryInputExt, ProviderEntryInputExt,
    SessionInitEntryInputExt, SystemEntryInputExt, SystemMessageExt, UsagePayloadExt,
    UserEntryInputExt, UserMessageExt,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use context_management_contracts::ToolCallId;
use context_management_contracts::context::context_token_meter::PermissionMode;
use context_management_contracts::session::{
    AttachmentMessage, BoundaryMessage, ConversationMessage, Message, MessageBlock, MessageHead,
    MessageId, ParentType, PartKind,
};
use context_management_contracts::transcript::transcript::{
    AssistantEntryInput, AssistantMessage, ChainEntryBase, ChainEntryInput, EntryInput, EntryValue,
    MessageFlags, MessagePart, OperationEntryInput, OperationKind, ProviderEntry,
    ProviderEntryInput, ProviderMessage, SessionInitEntryInput, SystemEntryInput, SystemMessage,
    TranscriptMessage, TranscriptMessageInput, UsagePayload, UserContent, UserEntryInput,
    UserMessage,
};
use core_contracts::{SessionId, WorkspaceId};
use serde_json::{Value, json};

use crate::codeagent::session::ids::APP_VERSION;

/// init 条目顶层 `subtype` 的取值。
pub const INIT_SUBTYPE: &str = "init";
/// 元数据事实条目的 `subtype`（`type=system` 的 `MetadataChanged`）。
pub const METADATA_SUBTYPE: &str = "metadata_changed";
/// 压缩边界条目顶层 `subtype` 的取值。
pub const COMPACT_BOUNDARY_SUBTYPE: &str = "compact_boundary";
/// 回退边界条目顶层 `subtype` 的取值。
pub const REVERT_BOUNDARY_SUBTYPE: &str = "revert_boundary";
/// 斜杠命令消息的 `subtype`。
pub const COMMAND_SUBTYPE: &str = "command";
/// hook 结果消息的 `subtype`。
pub const HOOK_RESULT_SUBTYPE: &str = "hook_result";

/// 记录当前工作目录的元数据写入方名（`MetadataChanged.plugin_name`）。
pub const CWD_META_PLUGIN: &str = "session-meta-cwd";
/// 当前工作目录在元数据里的字段名（`MetadataChanged.name`）。
pub const CWD_META_FIELD: &str = "cwd";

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
/// 会话消息条目的消息体字段。
const MESSAGE: &str = "message";
/// 助手消息体里的提供方标识。
const PROVIDER_ID: &str = "providerId";
/// 助手消息体里的模型标识。
const MODEL_ID: &str = "modelId";
/// 真实用户提示的标记：产生方在消息头元数据里写 `true`，条目落为顶层 `isUserPrompt`。
const USER_PROMPT: &str = "isUserPrompt";
/// 元数据事实条目的写入方字段（`MetadataChanged.plugin_name`）。
const META_PLUGIN: &str = "plugin_name";
/// 元数据事实条目的字段名字段（`MetadataChanged.name`）。
const META_NAME: &str = "name";
/// 元数据事实条目的值字段（`MetadataChanged.value`）。
const META_VALUE: &str = "value";
/// 元数据事实条目的删除标记（`MetadataChanged.deleted`）。
const META_DELETED: &str = "deleted";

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

/// 把 `Message` 编码为转录条目：只填契约类型的字段，磁盘形态由契约的 serde 给出。
///
/// 条目顶层的 `type` 是消息的类型；附件和扩展的提供方类型与元数据写进内层 `message`；
/// 两个边界写成 `type=system` 加边界 `subtype`。消息头的扩展元数据平铺到条目顶层，
/// 静音标记只写 `true`。
pub fn message_entry(message: &Message, cwd: &Path) -> TranscriptMessageInput {
    let head = message.head();
    let chain = chain_input(Some(head.uuid.clone()), &head.timestamp, cwd);
    let mut meta = head.meta.clone();
    meta.remove(MUTE);
    meta.remove(MUTE_SNAKE);
    if head.is_mute {
        meta.insert(MUTE.to_owned(), Value::Bool(true));
    }
    match message {
        Message::CompactBoundary(_) => {
            meta.insert(SUBTYPE.to_owned(), json!(COMPACT_BOUNDARY_SUBTYPE));
            let payload = SystemMessage::from_blocks(head.id.clone(), &[], false);
            TranscriptMessageInput::System(SystemEntryInput::new(chain, meta, Some(payload)))
        }
        Message::RevertBoundary(_) => {
            meta.insert(SUBTYPE.to_owned(), json!(REVERT_BOUNDARY_SUBTYPE));
            let payload = SystemMessage::from_blocks(head.id.clone(), &[], false);
            TranscriptMessageInput::System(SystemEntryInput::new(chain, meta, Some(payload)))
        }
        Message::Attachment(body) | Message::Extension(body) => {
            let provider_message = ProviderMessage {
                provider_type: body.subtype.clone(),
                content: body.content.clone(),
                part_kind: body.part_kind,
                message_id: (!head.id.0.is_empty()).then(|| head.id.0.clone()),
            };
            let entry = ProviderEntryInput::new(chain, meta, provider_message);
            if matches!(message, Message::Attachment(_)) {
                TranscriptMessageInput::Attachment(entry)
            } else {
                TranscriptMessageInput::Extension(entry)
            }
        }
        Message::System(body) => {
            if let Some(subtype) = body
                .subtype
                .as_deref()
                .filter(|subtype| !is_reserved_subtype(subtype))
            {
                meta.insert(SUBTYPE.to_owned(), json!(subtype));
            }
            let payload =
                SystemMessage::from_blocks(head.id.clone(), &body.content, body.synthesized);
            TranscriptMessageInput::System(SystemEntryInput::new(chain, meta, Some(payload)))
        }
        Message::User(body) => {
            if let Some(subtype) = &body.subtype {
                meta.insert(SUBTYPE.to_owned(), json!(subtype));
            }
            let is_user_prompt = meta
                .remove(USER_PROMPT)
                .and_then(|value| value.as_bool())
                .unwrap_or(false);
            let message =
                UserMessage::from_blocks(head.id.clone(), &body.content, body.synthesized);
            TranscriptMessageInput::User(UserEntryInput::new(chain, meta, message, is_user_prompt))
        }
        Message::Assistant(body) => {
            let metadata = assistant_metadata(&meta);
            let usage = body.usage.map(UsagePayloadExt::from_usage);
            let message = AssistantMessage {
                id: head.id.clone(),
                kind: "message".to_owned(),
                role: "assistant".to_owned(),
                content: body.content.iter().map(MessagePartExt::to_part).collect(),
                provider_id: meta
                    .get(PROVIDER_ID)
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                model_id: meta
                    .get(MODEL_ID)
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                metadata: (!metadata.is_empty()).then_some(metadata),
                usage,
                is_api_error: body.is_api_error,
                stop_reason: body.stop_reason.clone(),
                model_response_id: body.model_response_id.clone(),
                synthesized: body.synthesized,
            };
            TranscriptMessageInput::Assistant(AssistantEntryInput::new(chain, message))
        }
        Message::Tool(body) => {
            // 工具结果与用户输入共用 `type=user`。不带结果块的旧工具消息要保留角色。
            if !body
                .content
                .iter()
                .any(|block| matches!(block, MessageBlock::ToolResult { .. }))
            {
                meta.insert("codeagentMessageKind".to_owned(), json!("tool"));
            }
            let message = UserMessage {
                id: head.id.clone(),
                role: "user".to_owned(),
                content: UserContent::Parts(
                    body.content.iter().map(MessagePartExt::to_part).collect(),
                ),
                synthesized: body.synthesized,
                metadata: None,
            };
            TranscriptMessageInput::User(UserEntryInput::new(chain, meta, message, false))
        }
    }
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

/// 旧文件的 init 记录：`type=system`、`isMeta=true`，没有顶层 `subtype`，会话上下文在 `message` 里。
pub fn is_legacy_init(entry: &EntryValue) -> bool {
    entry.get("isMeta").and_then(Value::as_bool) == Some(true)
        && entry
            .get(MESSAGE)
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

/// 助手消息的 `metadata`：模型标识、静音标记与来源细分之外的扩展属性。
fn assistant_metadata(meta: &BTreeMap<String, Value>) -> BTreeMap<String, Value> {
    meta.iter()
        .filter(|(key, _)| {
            !matches!(
                key.as_str(),
                PROVIDER_ID | MODEL_ID | MUTE | MUTE_SNAKE | SUBTYPE | USER_PROMPT
            )
        })
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

/// 盘点上条目投影为会话视图元素。
///
/// - `type=system` 且 `subtype=init`，或旧文件的 init 记录 → [`Projected::Init`]；
/// - 消息条目按契约类型反序列化后投影成会话消息；`type=operation` 等其余条目不进视图。
pub fn project(entry: &EntryValue) -> Projected {
    let kind = entry.get(TYPE).and_then(Value::as_str);
    let subtype = entry.get(SUBTYPE).and_then(Value::as_str);
    if kind == Some("system") {
        if subtype == Some(INIT_SUBTYPE) {
            return Projected::Init(init_info(entry));
        }
        if is_legacy_init(entry) {
            return Projected::Init(init_info(entry.get(MESSAGE).unwrap_or(entry)));
        }
    }
    if kind == Some("system")
        && matches!(
            subtype,
            Some(COMPACT_BOUNDARY_SUBTYPE | REVERT_BOUNDARY_SUBTYPE)
        )
    {
        return boundary_from_disk(entry);
    }
    let message = match kind {
        Some("system" | "user" | "assistant" | "attachment" | "extension" | "tool") => {
            serde_json::from_value::<TranscriptMessage>(entry.clone())
                .ok()
                .and_then(project_message)
                .or_else(|| project_legacy_message(entry, kind.unwrap_or_default()))
        }
        _ => None,
    };
    message.map_or(Projected::Other, Projected::Message)
}

// Old records may omit chain fields and use pre-v2 payload shapes. Keep
// their projection available while those transcripts are still supported.
fn project_legacy_message(entry: &EntryValue, kind: &str) -> Option<Message> {
    match kind {
        "attachment" => provider_from_disk(entry, false),
        "extension" => provider_from_disk(entry, true),
        _ => conversation_from_disk(entry, kind),
    }
}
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
                || (entry.get(USER_PROMPT).and_then(Value::as_bool) != Some(true)
                    && has_tool_result(&body.content)) =>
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

fn provider_from_disk(entry: &EntryValue, extension: bool) -> Option<Message> {
    let (payload, subtype_key) = match entry.get("message") {
        Some(message) if message.is_object() => (message, TYPE),
        _ => (entry, SUBTYPE),
    };
    let body = AttachmentMessage {
        head: restored_head(entry, MessageId(text_or_empty(payload.get("messageId")))),
        subtype: payload.get(subtype_key)?.as_str()?.to_owned(),
        content: payload.get("content")?.clone(),
        part_kind: payload
            .get("partKind")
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

fn has_tool_result(content: &[MessageBlock]) -> bool {
    content
        .iter()
        .any(|block| matches!(block, MessageBlock::ToolResult { .. }))
}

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
fn with_block_tag(block: &Value) -> Value {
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

/// 一条转录条目对会话当前工作目录的影响。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CwdMetaChange {
    /// 不是 cwd 元数据事实。
    NotCwd,
    /// 当前工作目录被写成这个目录。
    Set(PathBuf),
    /// 当前工作目录被删除（或写成非法值）：恢复时回退到记录目录。
    Cleared,
}

/// 解析 `MetadataChanged` 条目里的 cwd 事实。
///
/// 只认 `type=system`、`subtype=metadata_changed`、`plugin_name=session-meta-cwd`、
/// `name=cwd` 的条目：其他写入方的同名键不是会话工作目录。`deleted=true` 或值不是字符串时按
/// 删除处理；值按写入时的路径字符串恢复，不做规范化（与 init 条目一致）。
pub fn cwd_meta_change(entry: &EntryValue) -> CwdMetaChange {
    if entry.get(TYPE).and_then(Value::as_str) != Some("system")
        || entry.get(SUBTYPE).and_then(Value::as_str) != Some(METADATA_SUBTYPE)
        || entry.get(META_PLUGIN).and_then(Value::as_str) != Some(CWD_META_PLUGIN)
        || entry.get(META_NAME).and_then(Value::as_str) != Some(CWD_META_FIELD)
    {
        return CwdMetaChange::NotCwd;
    }
    if entry.get(META_DELETED).and_then(Value::as_bool) == Some(true) {
        return CwdMetaChange::Cleared;
    }
    match entry.get(META_VALUE).and_then(Value::as_str) {
        Some(directory) if !directory.is_empty() => CwdMetaChange::Set(PathBuf::from(directory)),
        _ => CwdMetaChange::Cleared,
    }
}

/// 边界条目：边界消息只带消息标识。
fn boundary_from_disk(entry: &EntryValue) -> Projected {
    let Some(message) = entry.get(MESSAGE) else {
        return Projected::Other;
    };
    let head = message_head(
        entry,
        entry.get("uuid"),
        entry.get("timestamp"),
        message,
        BTreeMap::new(),
    );
    let boundary = if entry.get(SUBTYPE).and_then(Value::as_str) == Some(COMPACT_BOUNDARY_SUBTYPE) {
        Message::CompactBoundary(BoundaryMessage { head })
    } else {
        Message::RevertBoundary(BoundaryMessage { head })
    };
    Projected::Message(boundary)
}

// 转录的链信息与扩展字段都使用 serde(flatten)。重开后链字段也可能出现在 meta，
// 不能把这些磁盘信封字段当作消息内容参与安全点校验。助手的内层 metadata 不经过这里。
fn extension_metadata(mut meta: BTreeMap<String, Value>) -> BTreeMap<String, Value> {
    for field in [
        "sessionId",
        "uuid",
        "parentUuid",
        "logicalParentUuid",
        "timestamp",
        "isSidechain",
        "cwd",
        "userType",
        "version",
        "format",
        "_codeagentRevision",
    ] {
        meta.remove(field);
    }
    meta
}

/// 契约里的转录消息 → 会话消息。
fn project_message(message: TranscriptMessage) -> Option<Message> {
    Some(match message {
        TranscriptMessage::User(entry) => {
            let mut meta = message_meta_from_flags(&entry.flags);
            meta.extend(extension_metadata(entry.meta));
            if entry.is_user_prompt {
                meta.insert(USER_PROMPT.to_owned(), Value::Bool(true));
            }
            let subtype = conversation_subtype(&meta);
            let tool = meta.remove("codeagentMessageKind") == Some(json!("tool"));
            let head = chain_head(&entry.chain, entry.message.id.clone(), meta);
            let body = ConversationMessage {
                head,
                subtype,
                content: user_content_to_blocks(&entry.message.content),
                model_response_id: None,
                usage: None,
                synthesized: entry.message.synthesized,
                is_api_error: false,
                stop_reason: None,
            };
            if tool || (!entry.is_user_prompt && has_tool_result(&body.content)) {
                Message::Tool(body)
            } else {
                Message::User(body)
            }
        }
        TranscriptMessage::Assistant(entry) => {
            let mut meta = entry.message.metadata.clone().unwrap_or_default();
            if let Some(provider_id) = &entry.message.provider_id {
                meta.insert(PROVIDER_ID.to_owned(), Value::String(provider_id.clone()));
            }
            if let Some(model_id) = &entry.message.model_id {
                meta.insert(MODEL_ID.to_owned(), Value::String(model_id.clone()));
            }
            let head = chain_head(&entry.chain, entry.message.id.clone(), meta);
            let body = ConversationMessage {
                head,
                subtype: None,
                content: parts_to_blocks(&entry.message.content),
                model_response_id: entry.message.model_response_id.clone(),
                usage: entry.message.usage.map(UsagePayloadExt::into_usage),
                synthesized: entry.message.synthesized,
                is_api_error: entry.message.is_api_error,
                stop_reason: entry.message.stop_reason.clone(),
            };
            Message::Assistant(body)
        }
        TranscriptMessage::System(entry) => {
            let mut meta = message_meta_from_flags(&entry.flags);
            meta.extend(extension_metadata(entry.meta));
            // 没有消息体的 system 条目是元数据记录，不进会话视图。
            let payload = entry.message?;
            let head = chain_head(&entry.chain, payload.id.clone(), meta);
            let subtype = head
                .meta
                .get(SUBTYPE)
                .and_then(Value::as_str)
                .map(str::to_owned);
            let body = ConversationMessage {
                head,
                subtype,
                content: parts_to_blocks(&payload.content),
                model_response_id: None,
                usage: None,
                synthesized: payload.synthesized,
                is_api_error: false,
                stop_reason: None,
            };
            Message::System(body)
        }
        TranscriptMessage::Attachment(entry) => {
            let body = provider_message_from_disk(entry);
            Message::Attachment(body)
        }
        TranscriptMessage::Extension(entry) => {
            let body = provider_message_from_disk(entry);
            Message::Extension(body)
        }
        TranscriptMessage::Operation(_) => return None,
    })
}

/// 附件/扩展条目 → 会话消息。
fn provider_message_from_disk(entry: ProviderEntry) -> AttachmentMessage {
    let head = chain_head(
        &entry.chain,
        entry
            .message
            .message_id
            .clone()
            .map(MessageId)
            .unwrap_or_default(),
        extension_metadata(entry.meta),
    );
    AttachmentMessage {
        head,
        subtype: entry.message.provider_type,
        content: entry.message.content,
        part_kind: entry.message.part_kind,
    }
}

fn conversation_subtype(meta: &BTreeMap<String, Value>) -> Option<String> {
    meta.get(SUBTYPE).and_then(Value::as_str).map(str::to_owned)
}

/// 链信息 + 消息头扩展元数据 → 会话消息头；落盘的消息一定持久化。
fn chain_head(
    chain: &ChainEntryBase,
    id: MessageId,
    mut meta: BTreeMap<String, Value>,
) -> MessageHead {
    // 静音标记是结构字段：读成消息头状态，不再留在扩展元数据里。
    let is_mute = meta
        .remove(MUTE)
        .or_else(|| meta.remove(MUTE_SNAKE))
        .and_then(|value| value.as_bool())
        .unwrap_or(false);
    MessageHead {
        id,
        uuid: chain.uuid.clone(),
        timestamp: chain.timestamp.clone(),
        is_persist: true,
        is_mute,
        meta,
    }
}

/// 旧边界条目（`type=system` + 边界 subtype）的消息头。
fn message_head(
    entry: &EntryValue,
    uuid: Option<&Value>,
    timestamp: Option<&Value>,
    message: &Value,
    meta: BTreeMap<String, Value>,
) -> MessageHead {
    MessageHead {
        id: MessageId(text_or_empty(message.get("id"))),
        uuid: text_or_empty(uuid),
        timestamp: text_or_empty(timestamp),
        is_persist: true,
        is_mute: entry_is_mute(entry),
        meta,
    }
}

/// `MessageFlags` 里有值的字段收回消息头元数据：转录只把非空的已知标志位写成字段。
fn message_meta_from_flags(flags: &MessageFlags) -> BTreeMap<String, Value> {
    let mut meta = BTreeMap::new();
    fn put(meta: &mut BTreeMap<String, Value>, key: &str, value: Option<Value>) {
        if let Some(value) = value {
            meta.insert(key.to_owned(), value);
        }
    }
    put(&mut meta, "isMeta", flags.is_meta.map(Value::Bool));
    put(
        &mut meta,
        "isAutoWakeUp",
        flags.is_auto_wake_up.map(Value::Bool),
    );
    put(
        &mut meta,
        "isCompactSummary",
        flags.is_compact_summary.map(Value::Bool),
    );
    put(&mut meta, "toolUseResult", flags.tool_use_result.clone());
    put(
        &mut meta,
        "isVisibleInTranscriptOnly",
        flags.is_visible_in_transcript_only.map(Value::Bool),
    );
    put(
        &mut meta,
        "entrypoint",
        flags.entrypoint.clone().map(Value::String),
    );
    put(
        &mut meta,
        "teamName",
        flags.team_name.clone().map(Value::String),
    );
    put(
        &mut meta,
        "agentName",
        flags.agent_name.clone().map(Value::String),
    );
    put(
        &mut meta,
        "promptId",
        flags.prompt_id.clone().map(Value::String),
    );
    put(
        &mut meta,
        "gitBranch",
        flags.git_branch.clone().map(Value::String),
    );
    put(&mut meta, "slug", flags.slug.clone().map(Value::String));
    put(
        &mut meta,
        "agentId",
        flags.agent_id.clone().map(Value::String),
    );
    meta
}

/// 用户消息内容 → 会话内容块：字符串按单个文本块读。
fn user_content_to_blocks(content: &UserContent) -> Vec<MessageBlock> {
    match content {
        UserContent::Text(text) => vec![MessageBlock::Text { text: text.clone() }],
        UserContent::Parts(parts) => parts_to_blocks(parts),
    }
}

fn parts_to_blocks(parts: &[MessagePart]) -> Vec<MessageBlock> {
    parts.iter().map(part_to_block).collect()
}

fn part_to_block(part: &MessagePart) -> MessageBlock {
    match part {
        MessagePart::Text { text } => MessageBlock::Text { text: text.clone() },
        MessagePart::Thinking { thinking } => MessageBlock::Thinking {
            thinking: thinking.clone(),
        },
        MessagePart::ToolUse { id, name, input } => MessageBlock::ToolUse {
            id: ToolCallId::new(id.clone()),
            name: name.clone(),
            input: input.clone(),
        },
        MessagePart::ToolResult {
            tool_use_id,
            content,
            is_error,
        } => MessageBlock::ToolResult {
            tool_use_id: ToolCallId::new(tool_use_id.clone()),
            content: content.clone(),
            is_error: *is_error,
        },
        MessagePart::Image { value } => MessageBlock::Image {
            value: value.clone(),
        },
        MessagePart::Document { value } => MessageBlock::Document {
            value: value.clone(),
        },
    }
}

/// 条目顶层的静音标记：`isMute`（本仓写入形态）优先，兼容蛇形 `is_mute`。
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
        } => {
            let mut value = json!({
                "type": "tool_result",
                "tool_use_id": tool_use_id,
                "content": content,
            });
            if *is_error {
                value["is_error"] = json!(true);
            }
            value
        }
        MessageBlock::Image { value } => typed_value("image", value),
        MessageBlock::Document { value } => typed_value("document", value),
    }
}

/// `{"type": kind, "value": value}` 形态的块。
fn typed_value(kind: &str, value: &Value) -> Value {
    json!({"type": kind, "value": value})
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
