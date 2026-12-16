use crate::session_management::compact::{
    CompactBoundary, CompactCompletedArgs, CompactManualRequestedArgs,
    CompactManualRequestedDecision, CompactTriggeredArgs, CompactTriggeredDecision,
    CompactionDelta, CompactionEnded, CompactionStarted, PostCompactDecision, PostCompactPayload,
    PreCompactDecision, PreCompactPayload, SessionCompacted,
};
use cordis_rs::Event;
use core_domain_events::EventEnvelope;

/// `session-management` 组件发布的 `session-management/pre/compact`，引擎调用前通过 `waterfall` 发布，允许扩展取消或覆盖压缩参数。
/// waterfall 事件不使用统一外层，`Args` 是原载荷。
pub struct CompactPreCompactEvent;

impl Event for CompactPreCompactEvent {
    const NAME: &'static str = "session-management/pre/compact";
    type Args = PreCompactPayload;
    type Output = PreCompactDecision;
}

/// `session-management/post/compact`，引擎返回候选后、校验及提交前通过 `waterfall` 发布；此阶段仅接受 Final。
/// waterfall 事件不使用统一外层，`Args` 是原载荷。
pub struct CompactPostCompactEvent;

impl Event for CompactPostCompactEvent {
    const NAME: &'static str = "session-management/post/compact";
    type Args = PostCompactPayload;
    type Output = PostCompactDecision;
}

/// `session-management/compact/completed`，压缩收尾后通过 `emit` 分发；业务属性放在 `EventEnvelope` 里，会话归属在外层。
pub struct CompactCompletedEvent;

impl Event for CompactCompletedEvent {
    const NAME: &'static str = "session-management/compact/completed";
    type Args = EventEnvelope<CompactCompletedArgs>;
    type Output = ();
}

/// `session-management/compact/triggered`，通过 `waterfall` 查询并接入可复用的预备摘要。
/// waterfall 事件不使用统一外层，`Args` 是原载荷。
pub struct CompactTriggeredEvent;

impl Event for CompactTriggeredEvent {
    const NAME: &'static str = "session-management/compact/triggered";
    type Args = CompactTriggeredArgs;
    type Output = CompactTriggeredDecision;
}

/// `session-management/compact/manual-requested`，通过 `waterfall` 允许响应式策略接管手动压缩。
/// waterfall 事件不使用统一外层，`Args` 是原载荷。
pub struct CompactManualRequestedEvent;

impl Event for CompactManualRequestedEvent {
    const NAME: &'static str = "session-management/compact/manual-requested";
    type Args = CompactManualRequestedArgs;
    type Output = CompactManualRequestedDecision;
}

/// `session-management/compaction/started`，自动或响应式压缩开始时通过 `emit` 分发；业务属性放在 `EventEnvelope` 里，会话归属在外层。
pub struct CompactionStartedEvent;

impl Event for CompactionStartedEvent {
    const NAME: &'static str = "session-management/compaction/started";
    type Args = EventEnvelope<CompactionStarted>;
    type Output = ();
}

/// `session-management/compaction/delta`，摘要增量事件，通过 `emit` 分发：只是通知，不参与决策；业务属性放在 `EventEnvelope` 里。
pub struct CompactionDeltaEvent;

impl Event for CompactionDeltaEvent {
    const NAME: &'static str = "session-management/compaction/delta";
    type Args = EventEnvelope<CompactionDelta>;
    type Output = ();
}

/// `session-management/compaction/ended`，压缩终态事件，通过 `emit` 分发：只是通知，不参与决策；业务属性放在 `EventEnvelope` 里。
pub struct CompactionEndedEvent;

impl Event for CompactionEndedEvent {
    const NAME: &'static str = "session-management/compaction/ended";
    type Args = EventEnvelope<CompactionEnded>;
    type Output = ();
}

/// `session-management/session/compacted`，提交完成后通过 `parallel` 分发并等待全部订阅方执行完成；
/// 业务属性与 SSE `session.compacted` 的载荷一一对应，会话归属在外层。
///
/// 订阅方在压缩收尾里重放 SessionStart hook（`compact`）并重新注入上下文；发布方等待它们完成后
/// 再结束压缩，压缩后的首次"先读修订、再以该修订追加"才不会与这些写入并发抢修订。
pub struct SessionCompactedEvent;

impl Event for SessionCompactedEvent {
    const NAME: &'static str = "session-management/session/compacted";
    type Args = EventEnvelope<SessionCompacted>;
    type Output = ();
}

/// `session-management/compact/boundary`，边界写入后通过 `emit` 发布；业务属性与 SSE `compact_boundary` 的载荷一一对应，会话归属在外层。
pub struct CompactBoundaryEvent;

impl Event for CompactBoundaryEvent {
    const NAME: &'static str = "session-management/compact/boundary";
    type Args = EventEnvelope<CompactBoundary>;
    type Output = ();
}
