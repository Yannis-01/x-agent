//! `session` 插件的消息编解码：`Message` 投影与转录条目之间的信封（设计决策 D12）、
//! init 条目、盘上条目的投影恢复，以及导出用的文本渲染。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use context_management_contracts::context::context_token_meter::{
    NormalizedTokenUsage, PermissionMode,
};
use context_management_contracts::pending_deps::ToolUseId;
use context_management_contracts::session::{
    Message, MessageBlock, MessageId, MessageKind, MessageRole, ParentType,
};
use context_management_contracts::transcript::{
    ChainEntryInput, EntryInput, EntryValue, MessageType, TranscriptMessageInput,
};
use core_contracts::{SessionId, WorkspaceId};
use serde_json::{Map, Value, json};

use crate::codeagent::session::ids::APP_VERSION;

/// init 条目 `message.subtype` 的取值。
pub const INIT_SUBTYPE: &str = "init";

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
    /// `is_meta` 的 init 条目。
    Init(InitInfo),
    /// 可进入会话视图的消息。
    Message(Message),
    /// 边界、元数据等不进入会话视图的条目。
    Other,
}

/// 构造会话的 init 条目：`type=system`、`is_meta=true`，`message` 记录会话身份；
/// `uuid` 留空由转录层分配。
pub fn init_entry(
    session_id: &SessionId,
    cwd: &Path,
    permission_mode: PermissionMode,
    workspace_id: Option<&WorkspaceId>,
    parent: Option<&SessionId>,
    parent_type: Option<ParentType>,
    timestamp: &str,
) -> EntryInput {
    let chain = chain_input(None, timestamp, cwd);
    let message = json!({
        "role": "system",
        "subtype": INIT_SUBTYPE,
        "sessionId": session_id,
        "cwd": chain.cwd,
        "permissionMode": permission_mode_name(permission_mode),
        "workspaceId": workspace_id,
        "parentSessionId": parent,
        "parentType": parent_type,
        "version": APP_VERSION,
    });
    EntryInput::TranscriptMessage(Box::new(transcript_input(
        chain,
        MessageType::System,
        Some(true),
        Some(message),
    )))
}

/// 把 `Message` 编码为转录条目。
///
/// 附件消息走独立的磁盘形态：`type=attachment`，载荷只放顶层 `attachment`，不写 `message`
/// 信封（读侧见 [`project`] 的附件条目分支）。其余消息仍用 `type`（角色）+ 顶层 `subtype`
/// （消息种类，`Conversation` 不写）+ `message` 投影信封。
///
/// 附件消息的内容不是「一个附件块」时（多个块或混入文本）退回信封形态：顶层 `attachment`
/// 只能装一个载荷，拆开写会丢内容。
pub fn message_entry(message: &Message, cwd: &Path) -> TranscriptMessageInput {
    let chain = chain_input(Some(message.uuid.clone()), &message.timestamp, cwd);
    let payload = attachment_payload(message);
    let is_attachment_entry = payload.is_some();
    let mut entry = match payload {
        Some(payload) => {
            let mut entry = transcript_input(chain, MessageType::Attachment, None, None);
            entry.attachment = Some(payload);
            entry
        }
        None => transcript_input(
            chain,
            disk_type(message.role),
            None,
            Some(envelope(message)),
        ),
    };
    // `Message.meta` 平铺到转录条目顶层；读取时由 `project` 收回到消息里。
    // `isCompactSummary` 有强类型字段，先映射过去，避免空字段覆盖扁平 map。
    entry.meta = message.meta.clone();
    if let Some(value) = entry
        .meta
        .remove("isCompactSummary")
        .and_then(|value| value.as_bool())
    {
        entry.is_compact_summary = Some(value);
    }
    // 消息种类落为条目顶层 `subtype`，与磁盘的 `type` + `subtype` 二级判别一致：压缩边界因此
    // 被转录层按边界建链（`parentUuid = null`、`logicalParentUuid = 写前链尾`），不靠信封字段。
    // 附件条目的种类已由磁盘 `type=attachment` 表达，不再重复写 `subtype`。
    if !is_attachment_entry && let Some(subtype) = subtype_name(message.kind) {
        entry
            .meta
            .insert(SUBTYPE.to_owned(), Value::String(subtype.to_owned()));
    }
    entry
}

/// 附件消息的顶层载荷：只有「种类为附件且内容恰好是一个附件块」才返回载荷。
///
/// 顶层 `attachment` 只能承载一个值，其余组合由 [`message_entry`] 退回信封形态。
fn attachment_payload(message: &Message) -> Option<Value> {
    if message.kind != MessageKind::Attachment {
        return None;
    }
    match message.content.as_slice() {
        [MessageBlock::Attachment(payload)] => Some(payload.clone()),
        _ => None,
    }
}

/// v2 操作条目：`type=system`、`subtype=v2op`，载荷放在顶层 `op` 字段。
///
/// 契约的 `EntryType::from_disk` 会把 `system` 归为消息条目；读侧在分类前先识别 `subtype=v2op`
/// 并当作操作条目处理（见 `transcript_jsonl::format::record_kind`），因此不需要契约新增类别。
pub(super) fn op_entry(op: Value, cwd: &Path, timestamp: &str) -> EntryInput {
    let chain = chain_input(None, timestamp, cwd);
    let mut meta = BTreeMap::new();
    meta.insert(
        "subtype".to_owned(),
        json!(crate::codeagent::transcript_jsonl::OP_SUBTYPE),
    );
    meta.insert("op".to_owned(), op);
    EntryInput::TranscriptMessage(Box::new(TranscriptMessageInput {
        chain,
        meta,
        r#type: MessageType::System,
        is_meta: None,
        is_auto_wake_up: None,
        is_compact_summary: None,
        tool_use_result: None,
        is_visible_in_transcript_only: None,
        attachment: None,
        message: None,
        entrypoint: None,
        team_name: None,
        agent_name: None,
        prompt_id: None,
        git_branch: None,
        slug: None,
        agent_id: None,
        source_tool_assistant_uuid: None,
    }))
}

/// 角色对应的盘上 `type`：`Tool` 角色落盘为 `user`，真实角色由信封 `role` 保留。
pub fn disk_type(role: MessageRole) -> MessageType {
    match role {
        MessageRole::User | MessageRole::Tool => MessageType::User,
        MessageRole::Assistant => MessageType::Assistant,
        MessageRole::System => MessageType::System,
    }
}

/// 把盘上条目投影为会话视图元素。
///
/// - `type` 不是 `user|assistant|system|attachment` → [`Projected::Other`]；
/// - 没有 `message` 信封的 `type=attachment` 条目：顶层 `attachment` 是载荷，合成一条 user 侧的
///   附件消息（附件没有独立角色，内容块就是载荷本身）；缺 `attachment` 时 → [`Projected::Other`]；
/// - 没有信封的其他条目 → [`Projected::Other`]；
/// - `is_meta == true` 且 `message.subtype == "init"` → [`Projected::Init`]；
/// - `message.role` 可识别 → [`Projected::Message`]：`uuid`/`timestamp` 取条目顶层（缺失为空串），
///   其余字段取自信封；没有信封字段的外部条目退化为基础投影（`id` 为空、`kind` 为
///   `Conversation`、无用量等）；
/// - 消息种类取条目顶层 `subtype`；`subtype` 缺失时 `type=attachment` 按附件消息、其余按
///   `Conversation`，不读信封里的 `kind`；
/// - 其余 → [`Projected::Other`]。
pub fn project(entry: &EntryValue) -> Projected {
    if !is_message_entry(entry) {
        return Projected::Other;
    }
    let Some(message) = entry.get("message").and_then(Value::as_object) else {
        return match attachment_entry(entry) {
            Some(message) => Projected::Message(message),
            None => Projected::Other,
        };
    };
    if entry
        .get("isMeta")
        .or_else(|| entry.get("is_meta"))
        .and_then(Value::as_bool)
        == Some(true)
        && message.get("subtype").and_then(Value::as_str) == Some(INIT_SUBTYPE)
    {
        return Projected::Init(init_info(message));
    }
    let Some(role) = message
        .get("role")
        .and_then(Value::as_str)
        .and_then(parse_role)
    else {
        return Projected::Other;
    };
    Projected::Message(Message {
        id: MessageId(text_or_empty(message.get("id"))),
        uuid: text_or_empty(entry.get("uuid")),
        role,
        kind: message_kind(entry),
        content: parse_blocks(message.get("content")),
        timestamp: text_or_empty(entry.get("timestamp")),
        model_response_id: optional_text(message.get("modelResponseId")),
        usage: parse_usage(message.get("usage")),
        synthesized: message
            .get("synthesized")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        is_api_error: message
            .get("isApiError")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        stop_reason: optional_text(message.get("stopReason")),
        is_persist: true,
        is_mute: false,
        meta: message_meta(entry),
    })
}

/// 附件条目（无信封）→ 会话消息：`type=attachment` 且顶层带 `attachment` 载荷。
///
/// 附件在会话里没有独立角色，统一按 user 侧注入；`id` 留空，由恢复流程按视图序补 `msg-{n}`
/// （与无信封的外部消息一致）。
fn attachment_entry(entry: &EntryValue) -> Option<Message> {
    if !is_attachment_type(entry) {
        return None;
    }
    let payload = entry.get("attachment")?.clone();
    Some(Message {
        id: MessageId(String::new()),
        uuid: text_or_empty(entry.get("uuid")),
        role: MessageRole::User,
        kind: MessageKind::Attachment,
        content: vec![MessageBlock::Attachment(payload)],
        timestamp: text_or_empty(entry.get("timestamp")),
        model_response_id: None,
        usage: None,
        synthesized: false,
        is_api_error: false,
        stop_reason: None,
        is_persist: true,
        is_mute: false,
        meta: message_meta(entry),
    })
}

/// 条目 `type` 是否为附件判别：附件条目不在信封里写角色与种类。
fn is_attachment_type(entry: &EntryValue) -> bool {
    entry.get("type").and_then(Value::as_str) == Some("attachment")
}

/// 消息种类：顶层 `subtype` 优先；附件条目没有 `subtype`，按磁盘 `type` 认成附件消息。
fn message_kind(entry: &EntryValue) -> MessageKind {
    entry
        .get(SUBTYPE)
        .and_then(Value::as_str)
        .and_then(parse_subtype)
        .or_else(|| is_attachment_type(entry).then_some(MessageKind::Attachment))
        .unwrap_or(MessageKind::Conversation)
}

/// 把转录条目顶层未识别的字段收回 `Message.meta`；`isCompactSummary` 是已知的线上字段，
/// 但对 `Message` 来说仍属于扩展元数据，所以也放进 meta。
fn message_meta(entry: &Value) -> BTreeMap<String, Value> {
    const KNOWN: &[&str] = &[
        "type",
        "subtype",
        "uuid",
        "parentUuid",
        "logicalParentUuid",
        "timestamp",
        "isSidechain",
        "cwd",
        "userType",
        "version",
        "_codeagentRevision",
        "session_id",
        "sessionId",
        "isMeta",
        "isAutoWakeUp",
        "toolUseResult",
        "isVisibleInTranscriptOnly",
        "attachment",
        "message",
        "entrypoint",
        "teamName",
        "agentName",
        "promptId",
        "gitBranch",
        "slug",
        "agentId",
        "sourceToolAssistantUuid",
    ];
    let Some(fields) = entry.as_object() else {
        return BTreeMap::new();
    };
    let mut meta: BTreeMap<String, Value> = fields
        .iter()
        .filter(|(key, _)| !KNOWN.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    if let Some(value) = fields.get("isCompactSummary") {
        meta.insert("isCompactSummary".to_owned(), value.clone());
    }
    meta
}

/// 恢复统计用：该条目是否因 `message.role` 不认识而被 [`project`] 丢弃。
///
/// 只做与 [`project`] 一致的判定，供恢复循环聚合计数；`project` 本身不改签名或行为。
pub fn drops_unknown_role(entry: &EntryValue) -> bool {
    if !is_message_entry(entry) {
        return false;
    }
    let Some(message) = entry.get("message").and_then(Value::as_object) else {
        return false;
    };
    message
        .get("role")
        .and_then(Value::as_str)
        .is_some_and(|role| parse_role(role).is_none())
}

/// 恢复统计用：该条目 `message.kind` 有值但不认识（[`project`] 会退化成 `Conversation`）。
pub fn unknown_message_kind(entry: &EntryValue) -> Option<&str> {
    if !is_message_entry(entry) {
        return None;
    }
    let message = entry.get("message")?.as_object()?;
    let kind = message.get("kind")?.as_str()?;
    parse_kind(kind).is_none().then_some(kind)
}

/// 消息种类在转录条目里的字段名：与磁盘 `type` 一起做二级判别（压缩/回退边界用 `system` +
/// `subtype`），不再在信封里另写 `kind`。
const SUBTYPE: &str = "subtype";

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

/// 导出用的消息文本：首行 `## [{timestamp}] {role} ({id})`，其后每块一行；每行以 `\n` 结尾。
pub fn render_message(message: &Message) -> String {
    let mut out = format!(
        "## [{}] {} ({})\n",
        message.timestamp,
        role_name(message.role),
        message.id.0
    );
    for block in &message.content {
        let line = match block {
            MessageBlock::Text(body) => format!("{body}\n"),
            MessageBlock::Thinking(thinking) => format!("[thinking] {thinking}\n"),
            MessageBlock::ToolUse { name, input, .. } => format!("→ {name} {input}\n"),
            MessageBlock::ToolResult {
                content, is_error, ..
            } => {
                let error = if *is_error { " (error)" } else { "" };
                format!("← {content}{error}\n")
            }
            MessageBlock::Image(value) => format!("[image] {value}\n"),
            MessageBlock::Document(value) => format!("[document] {value}\n"),
            MessageBlock::Attachment(value) => format!("[attachment] {value}\n"),
            MessageBlock::Extension(value) => format!("[extension] {value}\n"),
        };
        out.push_str(&line);
    }
    out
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

/// 组装转录消息条目：`chain`、`type`、`is_meta`、`message` 之外的字段本插件不使用。
///
/// `message` 为 `None` 表示该条目不带信封（附件条目把载荷放在顶层 `attachment`）。
fn transcript_input(
    chain: ChainEntryInput,
    r#type: MessageType,
    is_meta: Option<bool>,
    message: Option<Value>,
) -> TranscriptMessageInput {
    TranscriptMessageInput {
        chain,
        meta: BTreeMap::new(),
        r#type,
        is_meta,
        is_auto_wake_up: None,
        is_compact_summary: None,
        tool_use_result: None,
        is_visible_in_transcript_only: None,
        attachment: None,
        message,
        entrypoint: None,
        team_name: None,
        agent_name: None,
        prompt_id: None,
        git_branch: None,
        slug: None,
        agent_id: None,
        source_tool_assistant_uuid: None,
    }
}

/// 投影信封（D12）：角色、内容块、消息标识与种类，以及模型响应的元数据。
fn envelope(message: &Message) -> Value {
    json!({
        "role": role_name(message.role),
        "content": message.content.iter().map(block_value).collect::<Vec<_>>(),
        "id": message.id,
        "modelResponseId": message.model_response_id,
        "usage": message.usage.as_ref().map(usage_value),
        "synthesized": message.synthesized,
        "isApiError": message.is_api_error,
        "stopReason": message.stop_reason,
    })
}

/// 内容块对外的 JSON 形状。转录与对外通知共用，避免两处各自拼装出现字段漂移
/// （思考块的内容字段是 `thinking`，正文是 `text`）。
pub fn block_value(block: &MessageBlock) -> Value {
    match block {
        MessageBlock::Text(text) => json!({"type": "text", "text": text}),
        MessageBlock::Thinking(thinking) => json!({"type": "thinking", "thinking": thinking}),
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
        MessageBlock::Image(value) => typed_value("image", value),
        MessageBlock::Document(value) => typed_value("document", value),
        MessageBlock::Attachment(value) => typed_value("attachment", value),
        MessageBlock::Extension(value) => typed_value("extension", value),
    }
}

/// `{"type": kind, "value": value}` 形态的块。
fn typed_value(kind: &str, value: &Value) -> Value {
    json!({"type": kind, "value": value})
}

fn usage_value(usage: &NormalizedTokenUsage) -> Value {
    json!({
        "inputTokens": usage.input_tokens,
        "outputTokens": usage.output_tokens,
        "cacheCreationInputTokens": usage.cache_creation_input_tokens,
        "cacheReadInputTokens": usage.cache_read_input_tokens,
    })
}

/// `type` 属于消息类型。压缩/回退边界另在顶层带 `subtype`，但只有带 `message` 信封的条目才会
/// 投影成消息：外部写入的边界条目没有信封，按 [`Projected::Other`] 处理。
fn is_message_entry(entry: &EntryValue) -> bool {
    matches!(
        entry.get("type").and_then(Value::as_str),
        Some("user" | "assistant" | "system" | "attachment")
    )
}

fn init_info(message: &Map<String, Value>) -> InitInfo {
    InitInfo {
        cwd: message
            .get("cwd")
            .and_then(Value::as_str)
            .map(PathBuf::from)
            .unwrap_or_default(),
        permission_mode: message
            .get("permissionMode")
            .and_then(Value::as_str)
            .and_then(parse_permission_mode),
        workspace_id: message
            .get("workspaceId")
            .and_then(Value::as_str)
            .map(WorkspaceId::from),
        parent_session_id: message
            .get("parentSessionId")
            .and_then(Value::as_str)
            .map(SessionId::from),
        parent_type: message
            .get("parentType")
            .and_then(Value::as_str)
            .and_then(parse_parent_type),
        version: optional_text(message.get("version")),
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

/// 按块 `type` 解码；外部条目把 `content` 写成纯字符串时视为单个文本块，其余形态为空。
fn parse_blocks(content: Option<&Value>) -> Vec<MessageBlock> {
    match content {
        Some(Value::Array(blocks)) => blocks.iter().map(parse_block).collect(),
        Some(Value::String(text)) => vec![MessageBlock::Text(text.clone())],
        _ => Vec::new(),
    }
}

/// 按块 `type` 解码；类型未知或字段不全的块整体保留为 [`MessageBlock::Extension`]。
fn parse_block(block: &Value) -> MessageBlock {
    typed_block(block).unwrap_or_else(|| MessageBlock::Extension(block.clone()))
}

fn typed_block(block: &Value) -> Option<MessageBlock> {
    let text = |key: &str| block.get(key).and_then(Value::as_str);
    let value = || block.get("value").cloned();
    match block.get("type").and_then(Value::as_str)? {
        "text" => Some(MessageBlock::Text(text("text")?.to_owned())),
        "thinking" => Some(MessageBlock::Thinking(text("thinking")?.to_owned())),
        "tool_use" => Some(MessageBlock::ToolUse {
            id: ToolUseId(text("id")?.to_owned()),
            name: text("name")?.to_owned(),
            input: block.get("input")?.clone(),
        }),
        "tool_result" => Some(MessageBlock::ToolResult {
            tool_use_id: ToolUseId(text("tool_use_id")?.to_owned()),
            content: block.get("content")?.clone(),
            is_error: block
                .get("is_error")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }),
        "image" => Some(MessageBlock::Image(value()?)),
        "document" => Some(MessageBlock::Document(value()?)),
        "attachment" => Some(MessageBlock::Attachment(value()?)),
        "extension" => Some(MessageBlock::Extension(value()?)),
        _ => None,
    }
}

fn parse_usage(value: Option<&Value>) -> Option<NormalizedTokenUsage> {
    let value = value?;
    let tokens = |key: &str| value.get(key).and_then(Value::as_u64);
    Some(NormalizedTokenUsage {
        input_tokens: tokens("inputTokens")?,
        output_tokens: tokens("outputTokens")?,
        cache_creation_input_tokens: tokens("cacheCreationInputTokens")?,
        cache_read_input_tokens: tokens("cacheReadInputTokens")?,
    })
}

fn optional_text(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).map(str::to_owned)
}

fn text_or_empty(value: Option<&Value>) -> String {
    value.and_then(Value::as_str).unwrap_or_default().to_owned()
}

fn role_name(role: MessageRole) -> &'static str {
    match role {
        MessageRole::System => "system",
        MessageRole::User => "user",
        MessageRole::Assistant => "assistant",
        MessageRole::Tool => "tool",
    }
}

fn parse_role(name: &str) -> Option<MessageRole> {
    match name {
        "system" => Some(MessageRole::System),
        "user" => Some(MessageRole::User),
        "assistant" => Some(MessageRole::Assistant),
        "tool" => Some(MessageRole::Tool),
        _ => None,
    }
}

/// 消息种类对应的条目顶层 `subtype`；`Conversation` 是默认种类，不写 `subtype`。
fn subtype_name(kind: MessageKind) -> Option<&'static str> {
    match kind {
        MessageKind::Conversation => None,
        MessageKind::Attachment => Some("attachment"),
        MessageKind::HookResult => Some("hook_result"),
        MessageKind::Command => Some("command"),
        MessageKind::CompactBoundary => Some("compact_boundary"),
        MessageKind::RevertBoundary => Some("revert_boundary"),
    }
}

fn parse_subtype(name: &str) -> Option<MessageKind> {
    match name {
        "attachment" => Some(MessageKind::Attachment),
        "hook_result" => Some(MessageKind::HookResult),
        "command" => Some(MessageKind::Command),
        "compact_boundary" => Some(MessageKind::CompactBoundary),
        "revert_boundary" => Some(MessageKind::RevertBoundary),
        _ => None,
    }
}

/// 旧格式信封里 `message.kind` 的名称解析：只服务恢复统计（[`unknown_message_kind`]），
/// 新格式不再写该字段；名称与 `subtype` 共用，额外接受默认种类 `conversation`。
fn parse_kind(name: &str) -> Option<MessageKind> {
    match name {
        "conversation" => Some(MessageKind::Conversation),
        other => parse_subtype(other),
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session/codec/tests.rs"]
mod tests;
