use crate::session_management::compact::{
    CompactBoundary, CompactCompletedArgs, CompactManualRequestedArgs,
    CompactManualRequestedDecision, CompactTriggeredArgs, CompactTriggeredDecision,
    CompactionDelta, CompactionEnded, CompactionStarted, PostCompactDecision, PostCompactPayload,
    PreCompactDecision, PreCompactPayload, SessionCompacted,
};
use cordis_rs::Event;

/// 引擎调用前发布的 Cordis 事件 `pre/compact`，通过 `waterfall` 发布，允许扩展取消或覆盖压缩参数。
pub struct CompactPreCompactEvent;

impl Event for CompactPreCompactEvent {
    const NAME: &'static str = "pre/compact";
    type Args = PreCompactPayload;
    type Output = PreCompactDecision;
}

/// 引擎返回候选后、校验及提交前发布的 Cordis 事件 `post/compact`，通过 `waterfall` 发布；此阶段仅接受 Final。
pub struct CompactPostCompactEvent;

impl Event for CompactPostCompactEvent {
    const NAME: &'static str = "post/compact";
    type Args = PostCompactPayload;
    type Output = PostCompactDecision;
}

/// 压缩收尾后发布的 Cordis 事件 `compact/completed`，通过 `emit` 分发。
pub struct CompactCompletedEvent;

impl Event for CompactCompletedEvent {
    const NAME: &'static str = "compact/completed";
    type Args = CompactCompletedArgs;
    type Output = ();
}

/// 通过 `waterfall` 发布的 Cordis 事件 `compact/triggered`，查询并接入可复用的预备摘要。
pub struct CompactTriggeredEvent;

impl Event for CompactTriggeredEvent {
    const NAME: &'static str = "compact/triggered";
    type Args = CompactTriggeredArgs;
    type Output = CompactTriggeredDecision;
}

/// 通过 `waterfall` 发布的 Cordis 事件 `compact/manual-requested`，允许响应式策略接管手动压缩。
pub struct CompactManualRequestedEvent;

impl Event for CompactManualRequestedEvent {
    const NAME: &'static str = "compact/manual-requested";
    type Args = CompactManualRequestedArgs;
    type Output = CompactManualRequestedDecision;
}

/// 自动或响应式压缩开始时发布的 Cordis 事件 `compaction/started`，通过 `emit` 分发。
pub struct CompactionStartedEvent;

impl Event for CompactionStartedEvent {
    const NAME: &'static str = "compaction/started";
    type Args = CompactionStarted;
    type Output = ();
}

/// 摘要增量事件 `compaction/delta`，通过 `waterfall` 分发，输入与输出均为同一类型。
pub struct CompactionDeltaEvent;

impl Event for CompactionDeltaEvent {
    const NAME: &'static str = "compaction/delta";
    type Args = CompactionDelta;
    type Output = CompactionDelta;
}

/// 压缩终态事件 `compaction/ended`，通过 `waterfall` 分发，输入与输出均为同一类型。
pub struct CompactionEndedEvent;

impl Event for CompactionEndedEvent {
    const NAME: &'static str = "compaction/ended";
    type Args = CompactionEnded;
    type Output = CompactionEnded;
}

/// 提交完成后通过 `emit` 发布的 Cordis 事件 `session/compacted`，携带 SSE `session.compacted` 的载荷。
pub struct SessionCompactedEvent;

impl Event for SessionCompactedEvent {
    const NAME: &'static str = "session/compacted";
    type Args = SessionCompacted;
    type Output = ();
}

/// 边界写入后通过 `emit` 发布的 Cordis 事件 `compact/boundary`，携带 SSE `compact_boundary` 的载荷。
pub struct CompactBoundaryEvent;

impl Event for CompactBoundaryEvent {
    const NAME: &'static str = "compact/boundary";
    type Args = CompactBoundary;
    type Output = ();
}
