//! `session-management` 领域事件的 SDK 帧翻译。
//!
//! 会话回退、文件历史、元数据增量、上下文用量、压缩边界/开始/增量/终态与复读检测按信封
//! 整只落账（领域事件名 + 业务属性），读侧在这里翻成与旧闭包投影逐字段一致的 SDK 帧。
//! 需要会话事实（目录、创建时刻、父会话）的 `session.updated` 增量由发布方在构造信封前
//! 取好写进外层标签（`context-management-contracts` 的 `session_facts_tags`），翻译时带出。
//! 迁移前写入的记录不带信封来源、载荷已是整形后的形状：翻译函数按来源判别后交回直通，
//! wire 输出不变。

use super::{AdaptedEvent, EventAdapter};
use context_management_contracts::context::context_loopdetect::LoopDetectedSignal;
use context_management_contracts::context::context_usage::ContextUsage;
use context_management_contracts::message_facts_tags;
use context_management_contracts::session::file_backup::FileHistoryUpdatedPayload;
use context_management_contracts::session::message_notification::events::MessageTextPart;
use context_management_contracts::session::session::{
    MessageCreatedPayload, SessionClosedPayload, SessionCreatedPayload, SessionDeletedPayload,
};
use context_management_contracts::session::session_meta::{
    MetaChangedEntry, SessionMetaUpdatedPayload,
};
use context_management_contracts::session::session_meta_tag::TAG_NAME;
use context_management_contracts::session::session_revert::events::{
    MessageRemovedPayload, SessionRevertedPayload,
};
use context_management_contracts::session::{Message, MessageExt, PartKind};
use context_management_contracts::transcript::PartKindExt;
use context_management_contracts::session_management::compact::{
    CompactBoundary, CompactTrigger, CompactionDelta, CompactionEnded, CompactionStarted,
    SessionCompacted,
};
use context_management_contracts::session_facts_tags;
use context_management_contracts::session_slug;
use core_contracts::sse_event::PublicEventEnvelope;
use core_wire::events::file_history::EventFileHistoryUpdatedProperties;
use core_wire::events::message::{
    EventMessageCreatedProperties, EventMessagePartUpdatedProperties,
    EventMessageRemovedProperties, EventMessageUpdatedProperties, Part, TextPart, TextPartType,
};
use core_wire::events::session::{
    EventSessionCompactedProperties, EventSessionCreatedProperties, EventSessionDeletedProperties,
    EventSessionNextCompactionDeltaProperties, EventSessionNextCompactionEndedProperties,
    EventSessionNextCompactionEndedPropertiesReason as EndReason,
    EventSessionNextCompactionStartedProperties,
    EventSessionNextCompactionStartedPropertiesReason as StartReason,
    EventSessionRevertedProperties, EventSessionUpdatedProperties,
};
use core_wire::requests::prompt::PermissionModeInput;
use core_wire::responses::session::Session;
use sdk_integration_contracts::services::sse_output::SseOutputError;
use serde::Deserialize;
use serde_json::{Value, json};

// 消息的 SDK 名称已由 runtime 和 message 登记，这里只注册对应的领域名称。
pub(super) const ADAPTERS: &[(&str, EventAdapter)] = &[
    ("session-management/session/reverted", session_reverted),
    (
        "session-management/file-history/updated",
        file_history_updated,
    ),
    ("session-management/session/updated", session_updated),
    ("session-management/context/usage", context_usage),
    ("session-management/compact/boundary", compact_boundary),
    ("session-management/compaction/started", compaction_started),
    ("session-management/compaction/delta", compaction_delta),
    ("session-management/compaction/ended", compaction_ended),
    ("session-management/loop/detected", loop_detected),
    ("session-management/session/created", session_created),
    ("session.created", session_created),
    ("session-management/session/next/closed", session_closed),
    ("session.deleted", session_closed),
    ("session-management/session/next/deleted", session_deleted),
    ("session.next.deleted", session_deleted),
    ("session-management/message/created", message_created),
    (
        "session-management/message/body-updated",
        message_body_updated,
    ),
    ("session-management/message/text-part", message_text_part),
    ("session-management/message/removed", message_removed),
    ("session-management/session/compacted", session_compacted),
    ("session.compacted", session_compacted),
];

/// 发布这批信封的插件来源；旧闭包记录的合成信封没有来源。
const SOURCE: &str = "session-management";

/// 没有多项目概念时的项目标识，与会话查询返回的 `projectID` 一致。
const PROJECT_ID: &str = "default";

/// `ParentType::Root` 的序列化取值：无父会话由缺省的 `parentID` 表达，形态不重复输出。
const PARENT_TYPE_ROOT: &str = "root";

/// 元数据字段名 → `core-wire` `Session` 已有的顶层可选字段；映射固定，新增的元数据键只进
/// `metadata`。
const TOP_LEVEL_FIELD_OF: [(&str, &str); 3] = [
    (META_CUSTOM_TITLE, "customTitle"),
    (META_FIRST_PROMPT, "firstPrompt"),
    (TAG_NAME, "tag"),
];

/// 元数据字段名：用户设置的标题。
const META_CUSTOM_TITLE: &str = "custom_title";
/// 元数据字段名：首条 prompt。
const META_FIRST_PROMPT: &str = "first_prompt";
/// 元数据字段名：权限模式（与 permission 域的 `PERMISSION_MODE_META_NAME` 同值）。
const PERMISSION_MODE_META_NAME: &str = "permission_mode";

/// 这条记录是否来自 session-management 的信封路径；旧闭包时代的记录没有来源。
fn from_session_management(event: &PublicEventEnvelope) -> bool {
    event.source.as_deref() == Some(SOURCE)
}

/// 反序列化业务载荷；失败说明记录损坏，跳过且不重试。
fn payload<P>(event: &PublicEventEnvelope) -> Result<P, SseOutputError>
where
    P: for<'de> Deserialize<'de>,
{
    serde_json::from_value(event.properties.clone()).map_err(|_| SseOutputError::InvalidEnvelope)
}

/// 信封时间戳换算成 Unix 纪元起的毫秒数；解析失败按 0 处理。
fn time_ms(event: &PublicEventEnvelope) -> f64 {
    time::OffsetDateTime::parse(
        &event.timestamp,
        &time::format_description::well_known::Rfc3339,
    )
    .map(|moment| moment.unix_timestamp() as f64 * 1000.0 + f64::from(moment.millisecond()))
    .unwrap_or_default()
}

/// 信封外层的会话标识；会话级事件缺会话按损坏记录处理。
fn session_id(event: &PublicEventEnvelope) -> Result<String, SseOutputError> {
    event
        .session_id
        .clone()
        .ok_or(SseOutputError::InvalidEnvelope)
}

/// 外层标签里的会话事实。
fn fact<'a>(event: &'a PublicEventEnvelope, tag: &str) -> Option<&'a str> {
    event.meta.tags.as_ref()?.get(tag).map(String::as_str)
}


/// 没有任何标题来源时的会话标题，与会话查询的标题回退链终点一致。
const DEFAULT_TITLE: &str = "(session)";

/// 创建会话的请求里的 `title`：是非空字符串时有效。
fn requested_title(params: &std::collections::BTreeMap<String, Value>) -> Option<String> {
    match params.get("title") {
        Some(Value::String(title)) if !title.trim().is_empty() => Some(title.clone()),
        _ => None,
    }
}

/// 父子关系形态的序列化取值（与载荷上 `ParentType` 的 serde 形态一致）。
fn parent_type_text(
    parent_type: Option<context_management_contracts::session::ParentType>,
) -> Option<String> {
    parent_type
        .and_then(|parent_type| serde_json::to_value(parent_type).ok())
        .and_then(|value| value.as_str().map(str::to_owned))
}

/// `message.created` / `message.updated` 的 `info`：结构与 SDK 契约里的
/// `UserMessage` / `AssistantMessage` 一致：`id`、`sessionID`、`role` 直接放在
/// `info` 里。助手消息的 `parentID` 是它所回复的用户消息，客户端据此把回复归到
/// 对应的一轮；拿不到父消息时为 `null`。system 等角色没有对应的线上结构，返回
/// `None`。
fn message_info(
    message: &Message,
    session_id: &str,
    parent_id: Option<&str>,
    created_at: f64,
) -> Option<Value> {
    if message.head().is_mute {
        return None;
    }
    let role = match message {
        Message::System(_) | Message::CompactBoundary(_) | Message::RevertBoundary(_) => {
            return None;
        }
        // 工具结果是模型下一轮回复的输入：SDK 契约把它作为用户消息，客户端据它的 ID 认定后续回复的归属。
        Message::User(_) | Message::Tool(_) => "user",
        // 附件和扩展消息显示为用户消息；没有可显示的片段时没有通知。
        Message::Attachment(_) | Message::Extension(_) => {
            attachment_parts(session_id, message)?;
            "user"
        }
        Message::Assistant(_) => "assistant",
    };
    Some(json!({
        "id": message.head().id.0,
        "sessionID": session_id,
        "role": role,
        "time": { "created": created_at },
        "parentID": parent_id,
        "modelID": "",
        "providerID": "",
        "agent": "",
    }))
}

/// `message.removed` 的 `info`：与 `message.created` 相同的消息结构，再按
/// `message.rs` 的口径改写 `parentID`——用户角色的线上结构里没有这个字段，
/// 助手角色只接受字符串，两种情况下省略它，保证每一帧都能被 SDK 解码。
fn removable_message_info(mut info: Value) -> Option<Value> {
    let fields = info.as_object_mut()?;
    match fields.get("role").and_then(Value::as_str)? {
        "user" => {
            fields.remove("parentID");
        }
        "assistant" => {
            if !fields.get("parentID").is_some_and(Value::is_string) {
                fields.remove("parentID");
            }
        }
        _ => return None,
    }
    Some(info)
}

/// 附件或扩展消息给界面的片段，与消息接口里的片段一致；没有可显示的片段时为 `None`。
///
/// 片段类型取消息的 `part_kind`：元数据是对象时，它的字段就是片段的字段；元数据是
/// 字符串且片段类型为 `Text` / `Reasoning` 时，片段的文本就是这段字符串。标识字段
/// 在这里补齐，元数据里的同名字段以这里为准。
fn attachment_parts(session_id: &str, message: &Message) -> Option<Vec<Value>> {
    let attachment = message.provider()?;
    let part_kind = attachment.part_kind?;
    let mut part = match &attachment.content {
        Value::String(text) if matches!(part_kind, PartKind::Text | PartKind::Reasoning) => {
            let mut part = json!({ "text": text });
            // 线上的推理片段必须带起始时间：取消息头的创建时间。
            if matches!(part_kind, PartKind::Reasoning) {
                part["time"] = json!({ "start": created_ms(&attachment.head.timestamp) });
            }
            part
        }
        Value::Object(fields) => Value::Object(fields.clone()),
        _ => return None,
    };
    let message_id = &attachment.head.id.0;
    let fields = part.as_object_mut()?;
    for (key, value) in [
        ("id", Value::String(format!("{message_id}-0"))),
        ("sessionID", Value::String(session_id.to_owned())),
        ("messageID", Value::String(message_id.clone())),
        ("type", Value::String(part_kind.as_str().to_owned())),
    ] {
        fields.insert(key.to_owned(), value);
    }
    Some(vec![part])
}

/// 消息头的创建时间（RFC 3339）换算成 Unix 纪元起的毫秒数；解析失败按 0 处理。
fn created_ms(timestamp: &str) -> f64 {
    time::OffsetDateTime::parse(timestamp, &time::format_description::well_known::Rfc3339)
        .map(|moment| moment.unix_timestamp() as f64 * 1000.0 + f64::from(moment.millisecond()))
        .unwrap_or_default()
}

/// 触发来源的对外取值：wire 的 `reason` / `trigger` 只有 `auto` / `manual`（`reactive` 归 `auto`）。
fn trigger_text(trigger: CompactTrigger) -> &'static str {
    match trigger {
        CompactTrigger::Manual => "manual",
        CompactTrigger::Auto | CompactTrigger::Reactive => "auto",
    }
}

/// 压缩事件的摘要消息标识。
fn compact_summary_message_id(operation_id: &str) -> String {
    format!("compact-summary-{operation_id}")
}

/// `session-management/session/reverted` → `session.reverted`：目标消息、轮内检查点与可选快照。
fn session_reverted(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    if !from_session_management(event) {
        return Ok(None);
    }
    let payload: SessionRevertedPayload = payload(event)?;
    let session_id = session_id(event)?;
    let properties = EventSessionRevertedProperties {
        session_id,
        message_id: Some(payload.message_id.0.clone()),
        part_id: payload.part_id.as_ref().map(ToString::to_string),
        snapshot: payload.snapshot.as_ref().map(|snapshot| {
            snapshot
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect()
        }),
    };
    AdaptedEvent::new(properties).map(Some)
}

/// `session-management/file-history/updated` → `file_history.updated`：载荷只有会话 ID
/// （可选文件历史明细不发布）。
fn file_history_updated(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
    if !from_session_management(event) {
        return Ok(None);
    }
    let _: FileHistoryUpdatedPayload = payload(event)?;
    let properties = EventFileHistoryUpdatedProperties {
        session_id: session_id(event)?,
        file_history: None,
    };
    AdaptedEvent::new(properties).map(Some)
}

/// `session-management/session/updated` → `session.updated` 的元数据增量：`info` 是
/// `core-wire` 定义的会话结构，标题与变更项随载荷、目录与父子关系随外层标签带出。
///
/// 目录标签缺席说明发布时会话没有登记过事实：旧投影在此整条不发，这里按不可翻译跳过
/// 记录（重试也不可能得到不同的结果）。
fn session_updated(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    if !from_session_management(event) {
        return Ok(None);
    }
    let payload: SessionMetaUpdatedPayload = payload(event)?;
    let session_id = session_id(event)?;
    let Some(directory) = fact(event, session_facts_tags::DIRECTORY) else {
        return Err(SseOutputError::InvalidEnvelope);
    };
    let created_at = fact(event, session_facts_tags::CREATED_AT)
        .and_then(|created_at| created_at.parse::<f64>().ok())
        .unwrap_or_default();
    let info = session_info(
        &session_id,
        directory,
        created_at,
        time_ms(event),
        &payload.title,
        fact(event, session_facts_tags::PARENT_SESSION_ID),
        fact(event, session_facts_tags::PARENT_TYPE),
        &payload.changed_entries,
    )?;
    AdaptedEvent::new(EventSessionUpdatedProperties { session_id, info }).map(Some)
}

/// `session-management/context/usage` → `session.updated` 的用量增量：`info` 是给客户端
/// 做增量刷新的最小快照。
///
/// `SessionTokens` 没有独立的估算字段：缓存写入与命中之和放在 `cache.read`，已用的上下文
/// 总量放在 `contextTokens`，当前模型的窗口上限放在 `contextWindow`。客户端要「已用 + 窗口」
/// 两项都齐才换算占用比例，所以窗口解析不到（0）时仍照发，由客户端按未知处理。
///
/// `directory` 只在会话登记过工作目录时带上：客户端用它把这次测量绑定到当前工作区，缺了就
/// 丢弃整条测量——用量是会话级的，跨工作区的样本会让侧栏显示错误的占用。父会话与形态随
/// 标签一并带上，客户端合并这条 `session.updated` 时不会把父子关系覆盖成未知。
fn context_usage(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    if !from_session_management(event) {
        return Ok(None);
    }
    let payload: ContextUsage = payload(event)?;
    let session_id = session_id(event)?;
    let mut info = json!({
        "id": session_id,
        "tokens": {
            "input": payload.input_usage as f64,
            "output": payload.output_usage as f64,
            "cache": { "read": payload.cache_usage as f64 },
            "contextTokens": payload.estimate_total_usage as f64,
            "contextWindow": payload.context_window as f64,
        },
    });
    if let Some(directory) = fact(event, session_facts_tags::DIRECTORY) {
        info["directory"] = Value::String(directory.to_owned());
        if let Some(parent) = fact(event, session_facts_tags::PARENT_SESSION_ID) {
            info["parentID"] = json!(parent);
            if let Some(parent_type) = fact(event, session_facts_tags::PARENT_TYPE)
                && parent_type != PARENT_TYPE_ROOT
            {
                info["parentType"] = json!(parent_type);
            }
        }
    }
    Ok(Some(AdaptedEvent::from_parts(
        "session.updated",
        json!({ "sessionID": session_id, "info": info }),
    )))
}

/// `session-management/compact/boundary` → `compact_boundary`：不在 core-wire 契约里，
/// 按固定格式发 `{sessionID, trigger, preTokens, messageSummarized, preservedSegment}`。
fn compact_boundary(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    if !from_session_management(event) {
        return Ok(None);
    }
    let payload: CompactBoundary = payload(event)?;
    let session_id = session_id(event)?;
    Ok(Some(AdaptedEvent::from_parts(
        "compact_boundary",
        json!({
            "sessionID": session_id,
            "trigger": trigger_text(payload.trigger),
            "preTokens": payload.pre_tokens,
            "messageSummarized": payload.messages_summarized,
            "preservedSegment": payload.preserved_segment,
        }),
    )))
}

/// `session-management/compaction/started` → `session.next.compaction.started`。
fn compaction_started(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    if !from_session_management(event) {
        return Ok(None);
    }
    let payload: CompactionStarted = payload(event)?;
    AdaptedEvent::new(EventSessionNextCompactionStartedProperties {
        timestamp: time_ms(event),
        session_id: session_id(event)?,
        message_id: compact_summary_message_id(&payload.operation_id),
        reason: match payload.trigger {
            CompactTrigger::Manual => StartReason::Manual,
            CompactTrigger::Auto | CompactTrigger::Reactive => StartReason::Auto,
        },
    })
    .map(Some)
}

/// `session-management/compaction/delta` → `session.next.compaction.delta`：摘要增量正文。
fn compaction_delta(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    if !from_session_management(event) {
        return Ok(None);
    }
    let payload: CompactionDelta = payload(event)?;
    AdaptedEvent::new(EventSessionNextCompactionDeltaProperties {
        timestamp: time_ms(event),
        session_id: session_id(event)?,
        message_id: compact_summary_message_id(&payload.operation_id),
        text: payload.text,
    })
    .map(Some)
}

/// `session-management/compaction/ended` → `session.next.compaction.ended`：终态带摘要正文
/// 与近期轨迹，可选字段（preTokens / postTokens / summaryText / error）没有就不写。
fn compaction_ended(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    if !from_session_management(event) {
        return Ok(None);
    }
    let payload: CompactionEnded = payload(event)?;
    AdaptedEvent::new(EventSessionNextCompactionEndedProperties {
        timestamp: time_ms(event),
        session_id: session_id(event)?,
        message_id: compact_summary_message_id(&payload.operation_id),
        reason: match payload.trigger {
            CompactTrigger::Manual => EndReason::Manual,
            CompactTrigger::Auto | CompactTrigger::Reactive => EndReason::Auto,
        },
        text: payload.summary_text.clone().unwrap_or_default(),
        recent: payload.recent.unwrap_or_default(),
        pre_tokens: payload.pre_tokens.map(|count| count as f64),
        post_tokens: payload.post_tokens.map(|count| count as f64),
        compression_count: None,
        summary_text: payload.summary_text,
        error: payload.error,
    })
    .map(Some)
}

/// `session-management/loop/detected` → `loop.detected`：命中摘要与重试次数。
fn loop_detected(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    if !from_session_management(event) {
        return Ok(None);
    }
    let payload: LoopDetectedSignal = payload(event)?;
    let session_id = session_id(event)?;
    Ok(Some(AdaptedEvent::from_parts(
        "loop.detected",
        json!({
            "sessionID": session_id,
            "message": payload.message,
            "level": payload.level.as_str(),
            "retryCount": payload.retry_count,
            "detail": payload.detail,
            "count": payload.count,
        }),
    )))
}

/// `session-management/session/created` → `session.created`：目录、父子关系与请求标题
/// 都在载荷里，创建/更新时刻取信封时间。
fn session_created(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    if !from_session_management(event) {
        return Ok(None);
    }
    let payload: SessionCreatedPayload = payload(event)?;
    let session_id = session_id(event)?;
    let title = requested_title(&payload.params).unwrap_or_else(|| DEFAULT_TITLE.to_owned());
    let info = session_info(
        &session_id,
        &payload.cwd.to_string_lossy(),
        time_ms(event),
        time_ms(event),
        &title,
        payload.parent_session_id.as_ref().map(|parent| parent.as_str()),
        parent_type_text(Some(payload.parent_type)).as_deref(),
        &[],
    )?;
    AdaptedEvent::new(EventSessionCreatedProperties { session_id, info }).map(Some)
}

/// `session-management/session/next/closed` → `session.deleted`：会话关闭后不再可用，
/// 沿用 `session.deleted` 兼容既有客户端。目录、创建时刻、标题与父子关系是发布方在
/// 构造信封前取好的外层标签事实；标签缺席（会话没登记过）时退回载荷目录与信封时间。
fn session_closed(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    if !from_session_management(event) {
        return Ok(None);
    }
    let payload: SessionClosedPayload = payload(event)?;
    let session_id = session_id(event)?;
    let directory = fact(event, session_facts_tags::DIRECTORY)
        .map(str::to_owned)
        .or_else(|| payload.cwd.map(|cwd| cwd.to_string_lossy().into_owned()))
        .unwrap_or_default();
    let created_at = fact(event, session_facts_tags::CREATED_AT)
        .and_then(|created_at| created_at.parse::<f64>().ok())
        .unwrap_or_else(|| time_ms(event));
    let title = fact(event, session_facts_tags::TITLE)
        .filter(|title| !title.trim().is_empty())
        .unwrap_or(DEFAULT_TITLE)
        .to_owned();
    // 关闭载荷自带的父子关系是发布方确认的事实：优先于登记表标签。
    let parent = payload
        .parent_session_id
        .as_ref()
        .map(|parent| parent.as_str().to_owned())
        .or_else(|| fact(event, session_facts_tags::PARENT_SESSION_ID).map(str::to_owned));
    let parent_type = parent_type_text(payload.parent_type)
        .or_else(|| fact(event, session_facts_tags::PARENT_TYPE).map(str::to_owned));
    let info = session_info(
        &session_id,
        &directory,
        created_at,
        time_ms(event),
        &title,
        parent.as_deref(),
        parent_type.as_deref(),
        &[],
    )?;
    AdaptedEvent::new(EventSessionDeletedProperties { session_id, info }).map(Some)
}

/// `session-management/session/next/deleted` → `session.next.deleted`：通知型事件，
/// 只带会话标识。
fn session_deleted(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    if !from_session_management(event) {
        return Ok(None);
    }
    let _: SessionDeletedPayload = payload(event)?;
    let session_id = session_id(event)?;
    Ok(Some(AdaptedEvent::from_parts(
        "session.next.deleted",
        json!({ "sessionID": session_id }),
    )))
}

/// `session-management/message/created` → `message.created`：消息结构与父消息事实
/// （外层标签）整形为 SDK 的消息结构。不可对外表达的消息（静默、system、无可显示
/// 附件）跳过记录。
fn message_created(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    if !from_session_management(event) {
        return Ok(None);
    }
    let payload: MessageCreatedPayload = payload(event)?;
    let session_id = session_id(event)?;
    let parent_id = fact(event, message_facts_tags::PARENT_MESSAGE_ID);
    let info = message_info(&payload.message, &session_id, parent_id, time_ms(event))
        .ok_or(SseOutputError::InvalidEnvelope)?;
    // 用户消息的 parentID 和空父标识只能由兼容格式保留。
    if info["role"] == "assistant" && parent_id.is_some() {
        return AdaptedEvent::new(EventMessageCreatedProperties {
            session_id,
            info: serde_json::from_value(info).map_err(|_| SseOutputError::ConversionFailed)?,
        })
        .map(Some);
    }
    Ok(Some(AdaptedEvent::from_parts(
        "message.created",
        json!({ "sessionID": session_id, "info": info }),
    )))
}

/// `session-management/message/body-updated` → `message.updated`：会话写入产生的整条
/// 消息刷新，与 `message.created` 同一结构、同一父消息事实。
fn message_body_updated(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
    if !from_session_management(event) {
        return Ok(None);
    }
    let payload: MessageCreatedPayload = payload(event)?;
    let session_id = session_id(event)?;
    let parent_id = fact(event, message_facts_tags::PARENT_MESSAGE_ID);
    let info = message_info(&payload.message, &session_id, parent_id, time_ms(event))
        .ok_or(SseOutputError::InvalidEnvelope)?;
    // 用户消息的 parentID 和空父标识只能由兼容格式保留。
    if info["role"] == "assistant" && parent_id.is_some() {
        return AdaptedEvent::new(EventMessageUpdatedProperties {
            session_id,
            info: serde_json::from_value(info).map_err(|_| SseOutputError::ConversionFailed)?,
        })
        .map(Some);
    }
    Ok(Some(AdaptedEvent::from_parts(
        "message.updated",
        json!({ "sessionID": session_id, "info": info }),
    )))
}

/// `session-management/message/text-part` → `message.part.updated`：用户输入的
/// 可持久化文本片段，片段标识与历史查询一致。
fn message_text_part(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    if !from_session_management(event) {
        return Ok(None);
    }
    let payload: MessageTextPart = payload(event)?;
    let session_id = session_id(event)?;
    let message_id = payload.message_id.0;
    let part = Part::TextPart(TextPart {
        id: format!("{message_id}-{}", payload.index),
        session_id: session_id.clone(),
        message_id,
        field_type: TextPartType::Text,
        text: payload.text,
        synthetic: None,
        ignored: None,
        time: None,
        metadata: None,
    });
    AdaptedEvent::new(EventMessagePartUpdatedProperties {
        session_id,
        part,
        time: time_ms(event),
        task_id: None,
        agent_id: None,
        background_query: None,
    })
    .map(Some)
}

/// `session-management/message/removed` → `message.removed`：会话标识、消息标识与
/// 可选的消息结构。载荷里的可选 `info` 转不出来时只发标识，不丢整条通知。
fn message_removed(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    if !from_session_management(event) {
        return Ok(None);
    }
    let payload: MessageRemovedPayload = payload(event)?;
    let session_id = session_id(event)?;
    let info = payload
        .info
        .as_ref()
        .and_then(|info| removable_message_info(message_info(&info.message, &session_id, None, time_ms(event))?))
        .and_then(|info| serde_json::from_value(info).ok());
    AdaptedEvent::new(EventMessageRemovedProperties {
        session_id,
        message_id: payload.message_id.0.clone(),
        info,
    })
    .map(Some)
}

/// `session-management/session/compacted` → `session.compacted`：core-wire 只认
/// `sessionID` 与 `trigger`，其余统计项可选、没有就不写。
fn session_compacted(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    if !from_session_management(event) {
        return Ok(None);
    }
    let payload: SessionCompacted = payload(event)?;
    AdaptedEvent::new(EventSessionCompactedProperties {
        session_id: session_id(event)?,
        trigger: Some(trigger_text(payload.trigger).to_owned()),
        pre_compact_token_count: None,
        post_compact_token_count: None,
        compression_count: None,
    })
    .map(Some)
}

/// `session.updated` 元数据增量的 `info`：`core-wire` 定义的会话结构。
///
/// `title` 是事件的发布方解析好的显示标题。`core-wire` 要求必填、而会话没有对应数据的字段取
/// 固定值：`slug` 是会话 ID 派生的短标识，`version` 是本程序的版本号。
fn session_info(
    session_id: &str,
    directory: &str,
    created_at: f64,
    updated_at: f64,
    title: &str,
    parent_session_id: Option<&str>,
    parent_type: Option<&str>,
    changed: &[MetaChangedEntry],
) -> Result<Session, SseOutputError> {
    let mut info = json!({
        "id": session_id,
        "slug": session_slug(session_id),
        "projectID": PROJECT_ID,
        "directory": directory,
        "title": title,
        "version": env!("CARGO_PKG_VERSION"),
        "time": {
            "created": created_at,
            "updated": updated_at,
        },
    });
    // `core-wire` 的 `Session` 里父会话是声明的可选字段：有事实就写，没有就不写（不输出 null）。
    // 形态只在有父会话时才有信息量：`root` 已经由缺省的 `parentID` 表达。
    if let Some(parent) = parent_session_id {
        info["parentID"] = json!(parent);
        if let Some(parent_type) = parent_type
            && parent_type != PARENT_TYPE_ROOT
        {
            info["parentType"] = json!(parent_type);
        }
    }
    let mut metadata = serde_json::Map::new();
    for entry in changed {
        // 墓碑（`value` 为 `None`）表示该键已被删除：合并型客户端要的是「没有这个键」。
        let Some(value) = entry.value.as_ref() else {
            continue;
        };
        metadata.insert(entry.name.clone(), value.clone());
        // 顶层字段是强类型字符串，形态不符的值只留在 `metadata`。
        if let Some(text) = value.as_str().filter(|text| !text.trim().is_empty()) {
            mirror_top_level_field(&mut info, &entry.name, text);
        }
    }
    if !metadata.is_empty() {
        info["metadata"] = Value::Object(metadata);
    }
    serde_json::from_value(info).map_err(|_| SseOutputError::InvalidEnvelope)
}

/// 把一条变更镜像到已有的顶层字段。只处理能落到既有字段上的键：
///
/// - [`TOP_LEVEL_FIELD_OF`] 里的键直接写字符串；
/// - 权限模式写进 `permission_mode`（`core-wire` 的这个字段没有 camelCase 别名），值不是已知
///   模式时只留在 `metadata`，不让整条通知解析失败。
fn mirror_top_level_field(info: &mut Value, name: &str, text: &str) {
    if let Some((_, field)) = TOP_LEVEL_FIELD_OF.iter().find(|(key, _)| *key == name) {
        info[*field] = json!(text);
        return;
    }
    if name == PERMISSION_MODE_META_NAME
        && let Ok(mode) = serde_json::from_value::<PermissionModeInput>(json!(text))
    {
        info["permission_mode"] = json!(mode);
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/plugin/sdk_event_adapter/conversions/session_management.rs"]
mod tests;
