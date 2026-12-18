//! `session-management/context/usage` 的 Cordis 事件：`emit` 分发，订阅方接收用量快照。

use crate::context::context_usage::ContextUsage;
use cordis_rs::Event;
use core_domain_events::EventEnvelope;

/// `session-management/context/usage`，轮次结束、模型回复已落库后发布，供接口层投影成 SSE 通知；
/// 业务属性放在 `EventEnvelope` 里，会话归属在外层。
pub struct ContextUsageEvent;

impl Event for ContextUsageEvent {
    const NAME: &'static str = "session-management/context/usage";
    type Args = EventEnvelope<ContextUsage>;
    type Output = ();
}
