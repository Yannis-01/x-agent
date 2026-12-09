//! agent-runtime 进程内事件的测试构造：按运行时的发布方式给业务载荷套上统一外层。

use agent_runtime_contracts::services::execution_and_scheduling::LoopStageNotification;
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    self as ev, EventEnvelope, LoopStageEvent,
};
use cordis_plugin_sdk::Event;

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
