//! 将公开事件和控制帧转换为 SDK 的 SSE 输出格式。
mod data;
mod hook_management;
mod language_service;
mod mcp;
mod message;
mod permission;
mod runtime;
mod server;
mod session_management;
mod task_jobs;
mod team;

use super::adapted::AdaptedEvent;
use core_contracts::sse_event::PublicEventEnvelope;
use sdk_integration_contracts::services::sse_output::{
    SseOutputError, SseOutputFrame, SseWireFrame,
};
use std::{
    collections::HashMap,
    sync::LazyLock,
    time::{SystemTime, UNIX_EPOCH},
};

/// 按事件类型登记的转换函数：返回 `None` 表示这条记录保持原样输出。
type EventAdapter = fn(&PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError>;

static EVENT_ADAPTERS: LazyLock<HashMap<&str, EventAdapter>> = LazyLock::new(|| {
    HashMap::from([
        ("message.removed", message::removed as EventAdapter),
        ("permission.asked", permission::asked as EventAdapter),
        ("permission.replied", permission::replied as EventAdapter),
        ("permission.timeout", permission::timeout as EventAdapter),
        (
            "permission.mode_changed",
            permission::mode_changed as EventAdapter,
        ),
        (
            "permission.rules_updated",
            permission::rules_updated as EventAdapter,
        ),
        // 信封路径的权限事件按进程事件名落账，读侧同样翻译成 SDK 帧；
        // 上面的 wire 名键服务迁移前写入的旧记录。
        (
            "permission/session.mode_changed",
            permission::mode_changed as EventAdapter,
        ),
        (
            "permission/rules.updated",
            permission::rules_updated as EventAdapter,
        ),
        // 审批四事件同样双键：领域名键承接信封路径的新记录，wire 名键承接旧闭包
        // 时代的记录；两条长期授权结果与终态共用 permission.replied 的翻译。
        (
            "permission-approval/request.asked",
            permission::asked as EventAdapter,
        ),
        (
            "permission-approval/request.timed_out",
            permission::timeout as EventAdapter,
        ),
        (
            "permission-approval/request.resolved",
            permission::replied as EventAdapter,
        ),
        (
            "permission-approval/request.effect_resolved",
            permission::replied as EventAdapter,
        ),
        // 账本里的领域信封记录：读到这里才翻译成 SDK 帧；写入侧不做投影。
        (
            "agent-runtime/loop.llm_chunk_received",
            runtime::llm_chunk_received as EventAdapter,
        ),
        (
            "agent-runtime/loop.llm_block_received",
            runtime::llm_block_received as EventAdapter,
        ),
        (
            "agent-runtime/loop.tool_call_completed",
            runtime::tool_call_completed as EventAdapter,
        ),
        (
            "agent-runtime/loop.tool_call_progress",
            runtime::tool_call_progress as EventAdapter,
        ),
        (
            "agent-runtime/loop.tool_file_edited",
            runtime::tool_file_edited as EventAdapter,
        ),
        (
            "agent-runtime/loop.tool_file_watcher_updated",
            runtime::tool_file_watcher_updated as EventAdapter,
        ),
        (
            "agent-runtime/loop.live_token",
            runtime::live_token as EventAdapter,
        ),
        (
            "agent-runtime/loop.live_tool_phase",
            runtime::live_tool_phase as EventAdapter,
        ),
        // agent-runtime 第二批（旧闭包投影迁来）：状态、结算、回复认定与排队区事件。
        // 领域名键承接信封路径的新记录，wire 名键承接旧闭包时代的记录；旧记录不带信封
        // 来源、载荷已是整形后的形状，由翻译函数交回直通。状态迁移到空闲与运行失败是
        // 独立的领域事件（agent.idle / agent.failed），各自翻成 session.idle / session.error。
        (
            "agent-runtime/agent.status_changed",
            runtime::status_changed as EventAdapter,
        ),
        ("session.state_changed", runtime::status_changed as EventAdapter),
        ("agent-runtime/agent.idle", runtime::agent_idle as EventAdapter),
        ("session.idle", runtime::agent_idle as EventAdapter),
        (
            "agent-runtime/agent.completed",
            runtime::session_completed as EventAdapter,
        ),
        ("session.completed", runtime::session_completed as EventAdapter),
        ("agent-runtime/agent.failed", runtime::session_error as EventAdapter),
        ("session.error", runtime::session_error as EventAdapter),
        (
            "agent-runtime/loop.llm_reply_started",
            runtime::reply_started as EventAdapter,
        ),
        ("message.created", runtime::reply_started as EventAdapter),
        (
            "agent-runtime/loop.llm_reply_completed",
            runtime::reply_completed as EventAdapter,
        ),
        ("message.updated", runtime::reply_completed as EventAdapter),
        (
            "agent-runtime/queue.snapshot",
            runtime::queue_snapshot as EventAdapter,
        ),
        (
            "session.queued_command_snapshot",
            runtime::queue_snapshot as EventAdapter,
        ),
        (
            "agent-runtime/queue.consumed",
            runtime::queue_consumed as EventAdapter,
        ),
        (
            "session.queued_command_consumed",
            runtime::queue_consumed as EventAdapter,
        ),
        // MCP 问询与工具目录：键是领域事件名，读侧改出对外名与形状。
        (
            "mcp/elicitation.requested",
            mcp::elicitation_request as EventAdapter,
        ),
        (
            "mcp/elicitation.completed",
            mcp::elicitation_completed as EventAdapter,
        ),
        ("mcp/tools.changed", mcp::tools_changed as EventAdapter),
        // `lsp.updated`：领域事件名与对外名相同，新信封记录与迁移前的旧记录共用
        // 一个键；旧记录的载荷已是整形后的形状，由适配器交回直通。
        (
            "lsp.updated",
            language_service::updated as EventAdapter,
        ),
        // `task.*`：领域事件名与对外名相同，新信封记录与迁移前的旧记录共用一个键；
        // 旧记录不带信封来源且载荷已是剥好的形状，由适配器交回直通，直通口径注入
        // `sessionID` 与记录层的 `parentSessionID`。
        ("task.started", task_jobs::started as EventAdapter),
        ("task.progress", task_jobs::progress as EventAdapter),
        (
            "task.notification",
            task_jobs::notification as EventAdapter,
        ),
        // `team.*`：领域事件名与对外名相同，新信封记录与迁移前旧闭包写入的记录
        // 共用一个键；旧记录不带信封来源、载荷已是 wire 属性体，由翻译函数判别
        // 来源后交回直通，wire 输出不变。
        (
            "team.member.status.changed",
            team::status_changed as EventAdapter,
        ),
        (
            "team.member.mode.changed",
            team::mode_changed as EventAdapter,
        ),
        (
            "team.member.terminated",
            team::member_terminated as EventAdapter,
        ),
        ("team.inbox.message", team::inbox_message as EventAdapter),
        ("team.deleted", team::deleted as EventAdapter),
        // `session-management` 领域的信封记录：回退、文件历史、元数据增量、上下文用量、
        // 压缩边界/开始/增量/终态与复读检测。键是领域事件名，读侧改出对外名与形状；
        // 迁移前旧闭包写入的记录用对外名落账（如 `session.reverted`、`compact_boundary`），
        // 不带信封来源，由翻译函数判别后交回直通，wire 输出不变。两条 `session.updated`
        // 增量（元数据与用量）领域名不同、对外名相同，各登记一条。
        (
            "session-management/session/reverted",
            session_management::session_reverted as EventAdapter,
        ),
        (
            "session-management/file-history/updated",
            session_management::file_history_updated as EventAdapter,
        ),
        (
            "session-management/session/updated",
            session_management::session_updated as EventAdapter,
        ),
        (
            "session-management/context/usage",
            session_management::context_usage as EventAdapter,
        ),
        (
            "session-management/compact/boundary",
            session_management::compact_boundary as EventAdapter,
        ),
        (
            "session-management/compaction/started",
            session_management::compaction_started as EventAdapter,
        ),
        (
            "session-management/compaction/delta",
            session_management::compaction_delta as EventAdapter,
        ),
        (
            "session-management/compaction/ended",
            session_management::compaction_ended as EventAdapter,
        ),
        (
            "session-management/loop/detected",
            session_management::loop_detected as EventAdapter,
        ),
        // `session-management` 会话生命周期与消息事件（旧闭包投影迁来）：领域名键承接
        // 信封路径的新记录，对外名键（未被其它域占用的）承接旧闭包时代的记录；旧记录
        // 不带信封来源、载荷已是整形后的形状，由翻译函数判别后交回直通。
        // `message.created` / `message.updated` / `message.removed` 的对外名键已由
        // agent-runtime 与消息域占用，旧记录沿用各自的直通/翻译口径。
        (
            "session-management/session/created",
            session_management::session_created as EventAdapter,
        ),
        ("session.created", session_management::session_created as EventAdapter),
        (
            "session-management/session/next/closed",
            session_management::session_closed as EventAdapter,
        ),
        ("session.deleted", session_management::session_closed as EventAdapter),
        (
            "session-management/session/next/deleted",
            session_management::session_deleted as EventAdapter,
        ),
        (
            "session.next.deleted",
            session_management::session_deleted as EventAdapter,
        ),
        (
            "session-management/message/created",
            session_management::message_created as EventAdapter,
        ),
        (
            "session-management/message/body-updated",
            session_management::message_body_updated as EventAdapter,
        ),
        (
            "session-management/message/text-part",
            session_management::message_text_part as EventAdapter,
        ),
        (
            "session-management/message/removed",
            session_management::message_removed as EventAdapter,
        ),
        (
            "session-management/session/compacted",
            session_management::session_compacted as EventAdapter,
        ),
        (
            "session.compacted",
            session_management::session_compacted as EventAdapter,
        ),
        // `session.hook_*`：领域事件名与对外名相同（hook 旁路迁移为统一信封）；
        // 信封记录的领域载荷（snake_case、`exit_code` 整数）在读侧改出 wire 形状，
        // 旧直写口写入的记录不带信封来源且载荷已是 wire 形状，交回直通。
        (
            "session.hook_execution",
            hook_management::hook_execution as EventAdapter,
        ),
        (
            "session.hook_output",
            hook_management::hook_output as EventAdapter,
        ),
    ])
});
pub(super) fn convert(frame: &SseOutputFrame) -> Result<SseWireFrame, SseOutputError> {
    match frame {
        SseOutputFrame::Data {
            event,
            fact_id,
            parent_session_id,
            global,
        } => data::convert(
            event,
            fact_id,
            parent_session_id.as_deref(),
            *global,
            EVENT_ADAPTERS.get(event.r#type.as_str()).copied(),
        ),
        SseOutputFrame::Connected { epoch, .. } => {
            let id = control_event_id("connected");
            Ok(server::connected(epoch, Some(&id)))
        }
        SseOutputFrame::Heartbeat { interval_ms } => {
            let id = control_event_id("heartbeat");
            Ok(server::heartbeat(*interval_ms, Some(&id)))
        }
        SseOutputFrame::Reset {
            reason,
            current_event_id,
            ..
        } => Ok(server::stream_reset(reason, current_event_id)),
        SseOutputFrame::Checkpoint { .. } => Err(SseOutputError::ConversionFailed),
    }
}

/// 控制帧不是账本事实，id 在转换入口按发射时刻生成：`evt_{kind}_{Unix 毫秒}`，
/// kind 为 "connected" / "heartbeat"。connected 每条流只发一次、心跳间隔最短
/// 5 秒，同一条流内的 id 不会重复；id 只补齐 SDK 契约的信封形状，不进入游标，
/// 客户端不得用它做 Last-Event-ID 续传。
fn control_event_id(kind: &str) -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or_default();
    format!("evt_{kind}_{millis}")
}

/// 把一条公开事件记录翻译成对外事件名与对外载荷。
///
/// 账本保存的是领域事件名（例如 `agent-runtime/loop.live_token`）与业务载荷，
/// 对外事件名与载荷形态由契约规定（例如 `message.part.delta`）。SDK 的 SSE 输出
/// 已经在读侧做这层翻译；扩展事件通路原先直接转发账本原始记录，扩展收到的是
/// 契约未登记的领域事件名，会被边界校验丢弃。
///
/// 返回 `None` 表示这条记录没有对应的翻译，调用方按原样处理。
pub fn adapt_public_event(event: &PublicEventEnvelope) -> Option<(String, serde_json::Value)> {
    let visibility = event.visibility;
    if visibility != core_contracts::sse_event::EnvelopeVisibility::Public {
        return None;
    }
    let adapter = EVENT_ADAPTERS.get(event.r#type.as_str()).copied()?;
    adapter(event).ok().flatten().map(AdaptedEvent::into_parts)
}
