//! agent-runtime 进程内事件的测试构造：按运行时的发布方式给业务载荷套上统一外层。

use agent_runtime_contracts::services::execution_and_scheduling::LoopStageNotification;
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    self as ev, AgentLifecycle, AgentLoopStart, AgentLoopStartEvent, EventEnvelope, LoopStageEvent,
};
use cordis_plugin_sdk::Event;

/// 把一条 Agent 生命周期通知包成 agent-runtime 发布 `agent.*` / `loop.aborting` 等事件时使用的
/// 外层：来源标签取运行时的 `SOURCE`，会话标识取自载荷里的实例身份；业务载荷放在
/// `properties` 里。`name` 取对应事件类型的 `NAME`。
pub fn lifecycle_event(name: &str, lifecycle: AgentLifecycle) -> EventEnvelope<AgentLifecycle> {
    let session_id = lifecycle.identity.session_id.to_string();
    EventEnvelope::new(
        "evt_session_management_test",
        name,
        "2026-12-08T00:00:00.000Z",
        lifecycle,
    )
    .with_source(ev::SOURCE)
    .with_session_id(session_id)
}

/// 把一条轮次阶段通知包成 agent-runtime 发布 `loop.stage` 时使用的外层：来源标签取运行时的
/// `SOURCE`，会话标识取自载荷；业务载荷放在 `properties` 里。
pub fn stage_event(notification: LoopStageNotification) -> EventEnvelope<LoopStageNotification> {
    let session_id = notification.session_id.to_string();
    EventEnvelope::new(
        "evt_session_management_test",
        LoopStageEvent::NAME,
        "2026-12-08T00:00:00.000Z",
        notification,
    )
    .with_source(ev::SOURCE)
    .with_session_id(session_id)
}

/// 把一次“Loop 即将开始”的通知包成 agent-runtime 发布 `agent.loop_start` 时使用的外层：
/// 来源标签取运行时的 `SOURCE`，会话标识取自载荷。
pub fn loop_start_event(start: AgentLoopStart) -> EventEnvelope<AgentLoopStart> {
    let session_id = start.session_id.to_string();
    EventEnvelope::new(
        "evt_session_management_test",
        AgentLoopStartEvent::NAME,
        "2026-12-08T00:00:00.000Z",
        start,
    )
    .with_source(ev::SOURCE)
    .with_session_id(session_id)
}
