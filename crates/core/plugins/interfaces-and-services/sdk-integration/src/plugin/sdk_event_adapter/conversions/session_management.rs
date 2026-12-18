//! `session-management` 领域事件的 SDK 帧翻译。
//!
//! 会话回退、文件历史、元数据增量、上下文用量、压缩边界/开始/增量/终态与复读检测按信封
//! 整只落账（领域事件名 + 业务属性），读侧在这里翻成与旧闭包投影逐字段一致的 SDK 帧。
//! 需要会话事实（目录、创建时刻、父会话）的 `session.updated` 增量由发布方在构造信封前
//! 取好写进外层标签（`context-management-contracts` 的 `session_facts_tags`），翻译时带出。
//! 迁移前写入的记录不带信封来源、载荷已是整形后的形状：翻译函数按来源判别后交回直通，
//! wire 输出不变。

use super::AdaptedEvent;
use context_management_contracts::context::context_loopdetect::LoopDetectedSignal;
use context_management_contracts::context::context_usage::ContextUsage;
use context_management_contracts::session::file_backup::FileHistoryUpdatedPayload;
use context_management_contracts::session::session_meta::{
    MetaChangedEntry, SessionMetaUpdatedPayload,
};
use context_management_contracts::session::session_meta_tag::TAG_NAME;
use context_management_contracts::session::session_revert::events::SessionRevertedPayload;
use context_management_contracts::session_management::compact::{
    CompactBoundary, CompactTrigger, CompactionDelta, CompactionEnded, CompactionStarted,
};
use context_management_contracts::session_facts_tags;
use context_management_contracts::session_slug;
use core_contracts::sse_event::PublicEventEnvelope;
use core_wire::events::file_history::EventFileHistoryUpdatedProperties;
use core_wire::events::session::EventSessionRevertedProperties;
use core_wire::requests::prompt::PermissionModeInput;
use sdk_integration_contracts::services::sse_output::SseOutputError;
use serde::Deserialize;
use serde_json::{Value, json};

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
pub(super) fn session_reverted(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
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
pub(super) fn file_history_updated(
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
pub(super) fn session_updated(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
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
    );
    Ok(Some(AdaptedEvent::from_parts(
        "session.updated",
        json!({ "sessionID": session_id, "info": info }),
    )))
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
pub(super) fn context_usage(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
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
pub(super) fn compact_boundary(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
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
pub(super) fn compaction_started(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
    if !from_session_management(event) {
        return Ok(None);
    }
    let payload: CompactionStarted = payload(event)?;
    let session_id = session_id(event)?;
    Ok(Some(AdaptedEvent::from_parts(
        "session.next.compaction.started",
        json!({
            "timestamp": time_ms(event),
            "sessionID": session_id,
            "messageID": compact_summary_message_id(&payload.operation_id),
            "reason": trigger_text(payload.trigger),
        }),
    )))
}

/// `session-management/compaction/delta` → `session.next.compaction.delta`：摘要增量正文。
pub(super) fn compaction_delta(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
    if !from_session_management(event) {
        return Ok(None);
    }
    let payload: CompactionDelta = payload(event)?;
    let session_id = session_id(event)?;
    Ok(Some(AdaptedEvent::from_parts(
        "session.next.compaction.delta",
        json!({
            "timestamp": time_ms(event),
            "sessionID": session_id,
            "messageID": compact_summary_message_id(&payload.operation_id),
            "text": payload.text,
        }),
    )))
}

/// `session-management/compaction/ended` → `session.next.compaction.ended`：终态带摘要正文
/// 与近期轨迹，可选字段（preTokens / postTokens / summaryText / error）没有就不写。
pub(super) fn compaction_ended(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
    if !from_session_management(event) {
        return Ok(None);
    }
    let payload: CompactionEnded = payload(event)?;
    let session_id = session_id(event)?;
    let mut properties = json!({
        "timestamp": time_ms(event),
        "sessionID": session_id,
        "messageID": compact_summary_message_id(&payload.operation_id),
        // wire 的 reason 只有 auto / manual，按触发来源区分；
        // 失败与中止的明细走可选的 `error`。
        "reason": trigger_text(payload.trigger),
        "text": payload.summary_text.as_deref().unwrap_or_default(),
        "recent": payload.recent.as_deref().unwrap_or_default(),
    });
    if let Some(pre_tokens) = payload.pre_tokens {
        properties["preTokens"] = json!(pre_tokens as f64);
    }
    if let Some(post_tokens) = payload.post_tokens {
        properties["postTokens"] = json!(post_tokens as f64);
    }
    if let Some(summary_text) = &payload.summary_text {
        properties["summaryText"] = json!(summary_text);
    }
    if let Some(error) = &payload.error {
        properties["error"] = json!(error);
    }
    Ok(Some(AdaptedEvent::from_parts(
        "session.next.compaction.ended",
        properties,
    )))
}

/// `session-management/loop/detected` → `loop.detected`：命中摘要与重试次数。
pub(super) fn loop_detected(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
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
) -> Value {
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
    if changed.is_empty() {
        return info;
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
    info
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
