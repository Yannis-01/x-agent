//! 公开领域事件的接收侧入口。
//!
//! 业务插件只发布带统一外层的领域事件，不接触总线。分片、内容块、工具调用、
//! 文件变更和实时流由这里监听并接纳：校验外层可见性、按会话目录解析归属，
//! 然后把信封原样排队落盘——账本只记业务事实（领域事件名＋业务载荷），不做
//! 任何对外格式转换；SDK 帧的翻译在读侧完成。落盘结果不回传发布方
//! （fire-and-forget），失败只记日志；重开后的去重由发布键（事件标识）兜底。

use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use agent_runtime_contracts::services::execution_and_scheduling::events::EventEnvelope;
use cordis_plugin_sdk::Event as _;
use core_contracts::sse_event::{EventAppendInput, PublicEventEnvelope};
use core_runtime_services::event_scopes::EventScopesService;
use std::sync::Arc;

use super::service::SseEventBusService;

const LOG_TARGET: &str = "sdk_integration::sse_event_bus::ingress";

/// 成功写入且经过可见性与归属校验的运行进度。仅在同步回调期间借用领域事件。
#[derive(Clone, Copy)]
pub enum AcceptedProgress<'a> {
    Chunk(&'a ev::LlmChunkReceived),
    Block(&'a ev::LlmBlockReceived),
    ToolCompleted(&'a ev::ToolCallCompleted),
    ToolProgress(&'a ev::ToolCallProgress),
}

impl<'a> AcceptedProgress<'a> {
    fn session_id(self) -> &'a str {
        match self {
            Self::Chunk(chunk) => chunk.session_id.as_str(),
            Self::Block(block) => block.session_id.as_str(),
            Self::ToolCompleted(tool) => tool.session_id.as_str(),
            Self::ToolProgress(progress) => progress.session_id.as_str(),
        }
    }
}

/// 从落账输入重建的进程内进度：信封路径（注册器发布）不携带 typed 载荷，
/// 总线按事件名从载荷反序列化，实时预览不因迁移断链。
pub(super) enum ReconstructedProgress {
    Chunk(ev::LlmChunkReceived),
    Block(ev::LlmBlockReceived),
    ToolCompleted(ev::ToolCallCompleted),
    ToolProgress(ev::ToolCallProgress),
}

/// 按事件名从落账载荷重建进度；非进度事件返回 `None`。
pub(super) fn reconstruct_progress(input: &EventAppendInput) -> Option<ReconstructedProgress> {
    match input.event_type.as_str() {
        ev::LlmChunkReceivedEvent::NAME => serde_json::from_value(input.payload.clone())
            .ok()
            .map(ReconstructedProgress::Chunk),
        ev::LlmBlockReceivedEvent::NAME => serde_json::from_value(input.payload.clone())
            .ok()
            .map(ReconstructedProgress::Block),
        ev::ToolCallCompletedEvent::NAME => serde_json::from_value(input.payload.clone())
            .ok()
            .map(ReconstructedProgress::ToolCompleted),
        ev::ToolCallProgressEvent::NAME => serde_json::from_value(input.payload.clone())
            .ok()
            .map(ReconstructedProgress::ToolProgress),
        _ => None,
    }
}

/// 接收一个公开的模型分片：信封原样落盘。
pub(super) fn chunk(
    scopes: &Arc<EventScopesService>,
    service: &SseEventBusService,
    event: &EventEnvelope<ev::LlmChunkReceived>,
) {
    append(
        scopes,
        service,
        event,
        Some(AcceptedProgress::Chunk(&event.properties)),
    );
}

/// 接收一个公开的内容块状态：信封原样落盘。
pub(super) fn block(
    scopes: &Arc<EventScopesService>,
    service: &SseEventBusService,
    event: &EventEnvelope<ev::LlmBlockReceived>,
) {
    append(
        scopes,
        service,
        event,
        Some(AcceptedProgress::Block(&event.properties)),
    );
}

/// 接收一个公开的工具调用结束状态：信封原样落盘。被跳过和结果未知的事实
/// 也入账，读侧翻译时决定不发。
pub(super) fn tool_completed(
    scopes: &Arc<EventScopesService>,
    service: &SseEventBusService,
    event: &EventEnvelope<ev::ToolCallCompleted>,
) {
    append(
        scopes,
        service,
        event,
        Some(AcceptedProgress::ToolCompleted(&event.properties)),
    );
}

/// 接收一个公开的工具进度快照：信封原样落盘。
pub(super) fn tool_progress(
    scopes: &Arc<EventScopesService>,
    service: &SseEventBusService,
    event: &EventEnvelope<ev::ToolCallProgress>,
) {
    append(
        scopes,
        service,
        event,
        Some(AcceptedProgress::ToolProgress(&event.properties)),
    );
}

/// 接收一次公开的文件变更（工具视角）。
pub(super) fn file_edited(
    scopes: &Arc<EventScopesService>,
    service: &SseEventBusService,
    event: &EventEnvelope<ev::ToolCallFileEdit>,
) {
    append(scopes, service, event, None);
}

/// 接收一次公开的文件变更（文件系统视角）。
pub(super) fn file_watcher_updated(
    scopes: &Arc<EventScopesService>,
    service: &SseEventBusService,
    event: &EventEnvelope<ev::ToolCallFileEdit>,
) {
    append(scopes, service, event, None);
}

/// 接收一个实时文本分片：信封原样落盘，读侧转成实时形态的 `message.part.delta`。
pub(super) fn live_token(
    scopes: &Arc<EventScopesService>,
    service: &SseEventBusService,
    event: &EventEnvelope<ev::LiveToken>,
) {
    append(scopes, service, event, None);
}

/// 接收一个工具执行阶段实时信号：信封原样落盘，读侧转成实时形态的
/// `message.part.updated`。
pub(super) fn live_tool_phase(
    scopes: &Arc<EventScopesService>,
    service: &SseEventBusService,
    event: &EventEnvelope<ev::LiveToolPhase>,
) {
    append(scopes, service, event, None);
}

/// 共用落盘路径：可见性门禁、会话目录解析归属、信封原样追加并接受失败报警。
///
/// 存进 journal 的记录就是信封本身：事件名是领域事件名（`agent-runtime/...`），
/// 载荷是业务载荷；对外 wire 格式由读侧的 SDK 转换插件生成，账本不固化它。
fn append<P>(
    scopes: &Arc<EventScopesService>,
    service: &SseEventBusService,
    event: &EventEnvelope<P>,
    progress: Option<AcceptedProgress<'_>>,
) where
    P: serde::Serialize,
{
    if event.visibility != ev::EventVisibility::Public {
        return;
    }
    let Some(session_id) = event.session_id.clone() else {
        reject("event_without_session");
        return;
    };
    if let Some(progress) = progress
        && session_id != progress.session_id()
    {
        reject("event_session_mismatch");
        return;
    }
    // 归属只信宿主签发的会话目录：会话未绑定或已释放的事件直接丢弃。
    let Some(workspace) = scopes
        .0
        .session(&session_id)
        .and_then(|binding| binding.origin().workspace.clone())
    else {
        reject("event_session_unbound");
        return;
    };
    let envelope = match envelope_of(event, session_id, workspace.clone()) {
        Some(envelope) => envelope,
        None => {
            reject("envelope_payload_not_serializable");
            return;
        }
    };
    // 发布键与注册器发布路径统一为 `{编号}:{接收者}`：双轨期同一事实两条路只落一条。
    let key = format!(
        "{}:{}",
        envelope.uuid,
        envelope.session_id.as_deref().unwrap_or_default()
    );
    let input = EventAppendInput::from_envelope(envelope);
    if service
        .accept(
            Some(workspace),
            key,
            issued_at(),
            input,
            progress,
        )
        .is_err()
    {
        tracing::warn!(target: LOG_TARGET, "public_event_append_rejected");
    }
}

/// 把类型化业务载荷的信封转换成载荷为 JSON 的信封：外层字段逐项保留，
/// 归属填写解析出的目录。业务载荷序列化失败时返回 `None`。
fn envelope_of<P>(
    event: &EventEnvelope<P>,
    session_id: String,
    workspace: String,
) -> Option<PublicEventEnvelope>
where
    P: serde::Serialize,
{
    let properties = serde_json::to_value(&event.properties).ok()?;
    let mut envelope = PublicEventEnvelope::new(
        event.uuid.clone(),
        event.r#type.clone(),
        event.timestamp.clone(),
        properties,
    );
    envelope.visibility = event.visibility;
    envelope.source = event.source.clone();
    envelope.meta = event.meta.clone();
    envelope.version = event.version.clone();
    envelope.session_id = Some(session_id);
    envelope.workspace = Some(workspace);
    Some(envelope)
}

fn reject(reason: &'static str) {
    tracing::warn!(target: LOG_TARGET, reason, "public_event_rejected");
}

/// 当前时间，Unix 纪元起的纳秒数；系统时间早于纪元时为 0。
fn issued_at() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos().min(i64::MAX as u128) as i64)
        .unwrap_or_default()
}

#[cfg(test)]
#[path = "../../../tests/unit/plugin/sse_event_bus/ingress.rs"]
mod tests;
