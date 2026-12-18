use crate::session::session_meta::{
    MetaChangeAppliedPayload, MetaChangeDecision, MetaChangePayload, MetaCreatePayload,
    MetaResumePayload, SessionMetaUpdatedPayload,
};
use cordis_rs::Event;
use core_domain_events::EventEnvelope;

/// `session-management/pre/session-meta-change`，元数据变更前通过 `waterfall` 发布；订阅方的决策为 `Output`。
/// waterfall 事件不使用统一外层，`Args` 仍是带 `session_id` 的原载荷。
pub struct SessionMetaChangePreEvent;

impl Event for SessionMetaChangePreEvent {
    const NAME: &'static str = "session-management/pre/session-meta-change";
    type Args = MetaChangePayload;
    type Output = MetaChangeDecision;
}

/// `session-management/post/session-meta-change`，元数据生效后通过 `emit` 分发；业务属性放在 `EventEnvelope` 里，会话归属在外层。
pub struct SessionMetaChangePostEvent;

impl Event for SessionMetaChangePostEvent {
    const NAME: &'static str = "session-management/post/session-meta-change";
    type Args = EventEnvelope<MetaChangeAppliedPayload>;
    type Output = ();
}

/// `session-management/session-meta/create`，收到 `session-management/session/created` 后通过 `emit` 分发，业务属性带创建会话的请求参数。
///
/// 只在**新建**会话时发布：恢复只发 `session-management/session/state-restored`，不重跑初值 hook。
pub struct SessionMetaCreateEvent;

impl Event for SessionMetaCreateEvent {
    const NAME: &'static str = "session-management/session-meta/create";
    type Args = EventEnvelope<MetaCreatePayload>;
    type Output = ();
}

/// `session-management/session-meta/resume`，元数据回填结束后通过 `emit` 分发；业务属性放在 `EventEnvelope` 里，会话归属在外层。
pub struct SessionMetaResumeEvent;

impl Event for SessionMetaResumeEvent {
    const NAME: &'static str = "session-management/session-meta/resume";
    type Args = EventEnvelope<MetaResumePayload>;
    type Output = ();
}

/// `session-management/session/updated`，元数据变更的对外通知，经 `emit` 分发；业务属性放在 `EventEnvelope` 里，会话归属在外层。
/// 对外 SSE 事件名为 `session.updated`。
///
/// 由 session-meta 在 `MetadataChanged` 耐久提交并刷新 projection-cache 之后发布一次；
/// 领域插件不再各自发布本事件。
///
/// 载荷里的 `metadata_projection_revision` 只是辅助水位（并发下可能重复），订阅方比较先后
/// 请用 `transcript_revision`。并发中被更晚提交越过的写入不再补发通知。
pub struct SessionMetaUpdatedEvent;

impl Event for SessionMetaUpdatedEvent {
    const NAME: &'static str = "session-management/session/updated";
    type Args = EventEnvelope<SessionMetaUpdatedPayload>;
    type Output = ();
}
