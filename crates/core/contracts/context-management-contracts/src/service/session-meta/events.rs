use crate::session::session_meta::{
    MetaChangeDecision, MetaChangePayload, MetaCreateDecision, MetaCreatePayload,
    MetaResumePayload, SessionMetaUpdatedPayload,
};
use cordis_rs::Event;

/// 元数据变更前发布的 Cordis 事件 `pre/session-meta-change`，通过 `waterfall` 发布；订阅方的决策为 `Output`。
pub struct SessionMetaChangePreEvent;

impl Event for SessionMetaChangePreEvent {
    const NAME: &'static str = "pre/session-meta-change";
    type Args = MetaChangePayload;
    type Output = MetaChangeDecision;
}

/// 元数据生效后发布的 Cordis 事件 `post/session-meta-change`，通过 `emit` 分发。
pub struct SessionMetaChangePostEvent;

impl Event for SessionMetaChangePostEvent {
    const NAME: &'static str = "post/session-meta-change";
    type Args = MetaChangePayload;
    type Output = ();
}

/// 收到 `session/created` 后发布的 Cordis 事件 `session-meta/create`，通过 `waterfall` 发布并等待各插件写入初值。
///
/// 只在**新建**会话时发布：恢复只发 `session/state-restored`，不重跑初值 hook。
pub struct SessionMetaCreateEvent;

impl Event for SessionMetaCreateEvent {
    const NAME: &'static str = "session-meta/create";
    type Args = MetaCreatePayload;
    type Output = MetaCreateDecision;
}

/// 元数据回填结束后发布的 Cordis 事件 `session-meta/resume`，通过 `emit` 分发。
pub struct SessionMetaResumeEvent;

impl Event for SessionMetaResumeEvent {
    const NAME: &'static str = "session-meta/resume";
    type Args = MetaResumePayload;
    type Output = ();
}

/// 元数据变更的对外通知，经 `emit` 分发；对外 SSE 事件名为 `session.updated`。
///
/// 由 session-meta 在 `MetadataChanged` 耐久提交并刷新 projection-cache 之后发布一次；
/// 领域插件不再各自发布公共 `session/updated`。
///
/// 载荷里的 `metadata_projection_revision` 只是辅助水位（并发下可能重复），订阅方比较先后
/// 请用 `transcript_revision`。并发中被更晚提交越过的写入不再补发通知。
pub struct SessionMetaUpdatedEvent;

impl Event for SessionMetaUpdatedEvent {
    const NAME: &'static str = "session/updated";
    type Args = SessionMetaUpdatedPayload;
    type Output = ();
}
