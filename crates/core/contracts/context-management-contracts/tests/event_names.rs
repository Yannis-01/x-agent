//! core 本地定义的上下文内部 Cordis 事件统一使用 `域/事件` 命名；对外的 SSE 事件名另行约定。
//!
//! `session-management` 组件发布的通知事件 `Args` 都是 `EventEnvelope<业务属性>`，业务属性不再带
//! `session_id`，会话归属由订阅方经 `SessionEventEnvelope::session_id` 从外层读取。

use context_management_contracts::context::context_loopdetect::{
    LoopDetectedEvent, LoopDetectedSignal,
};
use context_management_contracts::context::context_usage::{ContextUsage, ContextUsageEvent};
use context_management_contracts::context::service::{
    ContextAnalyzeEvent, ContextQueryResultEvent,
};
use context_management_contracts::session::SessionDeletedPayload;
use context_management_contracts::session::file_backup::FileHistoryUpdatedPayload;
use context_management_contracts::session::service::file_backup::events::FileHistoryUpdatedEvent;
use context_management_contracts::session::service::session_get::SessionInfoGetEvent;
use context_management_contracts::session::service::session_meta::events::{
    SessionMetaChangePostEvent, SessionMetaChangePreEvent, SessionMetaCreateEvent,
    SessionMetaResumeEvent, SessionMetaUpdatedEvent,
};
use context_management_contracts::session::service::session_meta_cwd::events::{
    SessionCwdChangeEvent, SessionCwdChangeSyncEvent,
};
use context_management_contracts::session::service::session_revert::events::{
    MessageRemovedEvent, SessionRevertedEvent,
};
use context_management_contracts::session::service::session_worktree::{
    SessionWorktreeEnterEvent, SessionWorktreeExitEvent,
};
use context_management_contracts::session::session_meta::{
    MetaChangeAppliedPayload, MetaChangePayload, MetaChangeSource, MetaCreatePayload,
    MetaResumePayload, SessionMetaUpdatedPayload,
};
use context_management_contracts::session::session_meta_cwd::{
    CwdChangeKind, SessionCwdChangePayload,
};
use context_management_contracts::session::session_revert::events::{
    MessageRemovedPayload, SessionRevertedPayload,
};
use context_management_contracts::session::session_worktree::WorktreeExitAction;
use context_management_contracts::session::session_worktree::{
    SessionWorktreeEnterPayload, SessionWorktreeExitPayload,
};
use context_management_contracts::session_management::compact::PreCompactPayload;
use context_management_contracts::session_management::compact::compact::{
    CompactBoundary, CompactCompletedArgs, CompactionDelta, CompactionEnded, CompactionStarted,
    SessionCompacted,
};
use context_management_contracts::session_management::compact::compact_auto::TokenWarningState;
use context_management_contracts::session_management::compact::compact_auto::TokenWarningStateChangedArgs;
use context_management_contracts::session_management::service::compact::compact::events::{
    CompactBoundaryEvent, CompactCompletedEvent, CompactManualRequestedEvent,
    CompactPostCompactEvent, CompactPreCompactEvent, CompactTriggeredEvent, CompactionDeltaEvent,
    CompactionEndedEvent, CompactionStartedEvent, SessionCompactedEvent,
};
use context_management_contracts::session_management::service::compact::compact_auto::events::TokenWarningStateChangedEvent;
use context_management_contracts::{EventEnvelope, SessionEventEnvelope, SessionId};
use cordis_rs::Event;

/// 断言事件 `E` 的 `Args` 恰好是 `EventEnvelope<P>`：闭包参数类型与 `E::Args` 不一致时无法编译。
fn assert_envelope_args<E: Event>(_: fn(E::Args)) {}

#[test]
fn compact_events_use_session_management_names() {
    assert_eq!(
        CompactPreCompactEvent::NAME,
        "session-management/pre/compact"
    );
    assert_eq!(
        CompactPostCompactEvent::NAME,
        "session-management/post/compact"
    );
    assert_eq!(
        CompactCompletedEvent::NAME,
        "session-management/compact/completed"
    );
    assert_eq!(
        CompactTriggeredEvent::NAME,
        "session-management/compact/triggered"
    );
    assert_eq!(
        CompactManualRequestedEvent::NAME,
        "session-management/compact/manual-requested"
    );
    assert_eq!(
        TokenWarningStateChangedEvent::NAME,
        "session-management/compact/token-warning-state-changed"
    );
    assert_eq!(
        CompactionStartedEvent::NAME,
        "session-management/compaction/started"
    );
    assert_eq!(
        CompactionDeltaEvent::NAME,
        "session-management/compaction/delta"
    );
    assert_eq!(
        CompactionEndedEvent::NAME,
        "session-management/compaction/ended"
    );
    assert_eq!(
        SessionCompactedEvent::NAME,
        "session-management/session/compacted"
    );
    assert_eq!(
        CompactBoundaryEvent::NAME,
        "session-management/compact/boundary"
    );
}

#[test]
fn session_and_message_events_use_session_management_names() {
    assert_eq!(
        SessionRevertedEvent::NAME,
        "session-management/session/reverted"
    );
    assert_eq!(
        MessageRemovedEvent::NAME,
        "session-management/message/removed"
    );
    assert_eq!(
        SessionMetaChangePreEvent::NAME,
        "session-management/pre/session-meta-change"
    );
    assert_eq!(
        SessionMetaChangePostEvent::NAME,
        "session-management/post/session-meta-change"
    );
    assert_eq!(
        SessionMetaCreateEvent::NAME,
        "session-management/session-meta/create"
    );
    assert_eq!(
        SessionMetaResumeEvent::NAME,
        "session-management/session-meta/resume"
    );
    assert_eq!(
        SessionMetaUpdatedEvent::NAME,
        "session-management/session/updated"
    );
    assert_eq!(
        FileHistoryUpdatedEvent::NAME,
        "session-management/file-history/updated"
    );
    assert_eq!(
        SessionCwdChangeEvent::NAME,
        "session-management/session/cwd_change"
    );
    assert_eq!(
        SessionCwdChangeSyncEvent::NAME,
        "session-management/session/cwd_change_sync"
    );
    assert_eq!(
        SessionWorktreeEnterEvent::NAME,
        "session-management/session/worktree_enter"
    );
    assert_eq!(
        SessionWorktreeExitEvent::NAME,
        "session-management/session/worktree_exit"
    );
}

#[test]
fn context_events_use_session_management_names() {
    assert_eq!(
        ContextQueryResultEvent::NAME,
        "session-management/post/context/query"
    );
    assert_eq!(
        ContextAnalyzeEvent::NAME,
        "session-management/post/context/analyze"
    );
    assert_eq!(
        SessionInfoGetEvent::NAME,
        "session-management/post/session/get"
    );
    assert_eq!(ContextUsageEvent::NAME, "session-management/context/usage");
    assert_eq!(LoopDetectedEvent::NAME, "session-management/loop/detected");
}

#[test]
fn notification_events_wrap_properties_in_the_envelope() {
    assert_envelope_args::<CompactCompletedEvent>(|_: EventEnvelope<CompactCompletedArgs>| {});
    assert_envelope_args::<TokenWarningStateChangedEvent>(
        |_: EventEnvelope<TokenWarningStateChangedArgs>| {},
    );
    assert_envelope_args::<CompactionStartedEvent>(|_: EventEnvelope<CompactionStarted>| {});
    assert_envelope_args::<CompactionDeltaEvent>(|_: EventEnvelope<CompactionDelta>| {});
    assert_envelope_args::<CompactionEndedEvent>(|_: EventEnvelope<CompactionEnded>| {});
    assert_envelope_args::<SessionCompactedEvent>(|_: EventEnvelope<SessionCompacted>| {});
    assert_envelope_args::<CompactBoundaryEvent>(|_: EventEnvelope<CompactBoundary>| {});
    assert_envelope_args::<SessionRevertedEvent>(|_: EventEnvelope<SessionRevertedPayload>| {});
    assert_envelope_args::<MessageRemovedEvent>(|_: EventEnvelope<MessageRemovedPayload>| {});
    assert_envelope_args::<SessionMetaChangePostEvent>(
        |_: EventEnvelope<MetaChangeAppliedPayload>| {},
    );
    assert_envelope_args::<SessionMetaCreateEvent>(|_: EventEnvelope<MetaCreatePayload>| {});
    assert_envelope_args::<SessionMetaResumeEvent>(|_: EventEnvelope<MetaResumePayload>| {});
    assert_envelope_args::<SessionMetaUpdatedEvent>(
        |_: EventEnvelope<SessionMetaUpdatedPayload>| {},
    );
    assert_envelope_args::<FileHistoryUpdatedEvent>(
        |_: EventEnvelope<FileHistoryUpdatedPayload>| {},
    );
    assert_envelope_args::<SessionCwdChangeEvent>(|_: EventEnvelope<SessionCwdChangePayload>| {});
    assert_envelope_args::<SessionCwdChangeSyncEvent>(
        |_: EventEnvelope<SessionCwdChangePayload>| {},
    );
    assert_envelope_args::<SessionWorktreeEnterEvent>(
        |_: EventEnvelope<SessionWorktreeEnterPayload>| {},
    );
    assert_envelope_args::<SessionWorktreeExitEvent>(
        |_: EventEnvelope<SessionWorktreeExitPayload>| {},
    );
    assert_envelope_args::<ContextUsageEvent>(|_: EventEnvelope<ContextUsage>| {});
    assert_envelope_args::<LoopDetectedEvent>(|_: EventEnvelope<LoopDetectedSignal>| {});
}

#[test]
fn waterfall_events_keep_their_original_args() {
    // waterfall 的 Args 保持原类型：闭包参数就是原载荷，pre 的载荷仍带 session_id。
    fn assert_same<E: Event>(_: fn(E::Args)) {}
    assert_same::<CompactPreCompactEvent>(|_: PreCompactPayload| {});
    assert_same::<SessionMetaChangePreEvent>(|_: MetaChangePayload| {});
}

#[test]
fn meta_change_applied_payload_drops_the_session_id() {
    let change = MetaChangePayload {
        session_id: SessionId::new("s1"),
        name: "title".to_owned(),
        plugin_name: "session-meta-title".to_owned(),
        old_value: None,
        value: serde_json::Value::String("t".to_owned()),
        source: MetaChangeSource::Set,
    };
    let applied = MetaChangeAppliedPayload::from(change);
    assert_eq!(applied.name, "title");
    assert_eq!(applied.plugin_name, "session-meta-title");
    assert!(applied.old_value.is_none());
    assert_eq!(applied.value, serde_json::Value::String("t".to_owned()));
    assert_eq!(applied.source, MetaChangeSource::Set);
}

#[test]
fn session_less_payloads_construct_without_a_session_id() {
    let _file_history = FileHistoryUpdatedPayload {};
    let _deleted = SessionDeletedPayload {
        parent_session_id: None,
        parent_type: None,
    };
    let _warning = TokenWarningStateChangedArgs {
        state: TokenWarningState {
            percent_left: 50_u32,
            is_above_warning_threshold: false,
            is_above_error_threshold: false,
            is_above_auto_compact_threshold: false,
            is_at_blocking_limit: false,
        },
    };
    let _cwd = SessionCwdChangePayload {
        kind: CwdChangeKind::SessionDirectory,
        previous_directory: std::path::PathBuf::from("/a"),
        directory: std::path::PathBuf::from("/b"),
        trusted: true,
    };
    let _exit = SessionWorktreeExitPayload {
        action: WorktreeExitAction::Remove,
        original_cwd: std::path::PathBuf::from("/a"),
        worktree_path: std::path::PathBuf::from("/w"),
        worktree_branch: None,
    };
}

#[test]
fn session_event_envelope_reads_the_outer_session_id() {
    let envelope: EventEnvelope<()> = EventEnvelope::new(
        "u1",
        "session-management/session/compacted",
        "2026-01-01T00:00:00.000Z",
        (),
    )
    .with_session_id("s1");
    assert_eq!(envelope.session_id(), SessionId::new("s1"));

    let bare: EventEnvelope<()> = EventEnvelope::new(
        "u2",
        "session-management/session/compacted",
        "2026-01-01T00:00:00.000Z",
        (),
    );
    assert!(bare.session_id().is_empty());
}
