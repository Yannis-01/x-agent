//! core 本地定义的上下文内部 Cordis 事件统一使用 `域/事件` 命名；对外的 SSE 事件名另行约定。

use context_management_contracts::session::service::file_backup::events::FileHistoryUpdatedEvent;
use context_management_contracts::session::service::session_get::SessionInfoGetEvent;
use context_management_contracts::session::service::session_meta::events::{
    SessionMetaChangePostEvent, SessionMetaChangePreEvent, SessionMetaCreateEvent,
    SessionMetaResumeEvent, SessionMetaUpdatedEvent,
};
use context_management_contracts::session::service::session_revert::events::{
    MessageRemovedEvent, SessionRevertedEvent,
};
use context_management_contracts::session_management::service::compact::compact::events::{
    CompactBoundaryEvent, CompactCompletedEvent, CompactManualRequestedEvent,
    CompactPostCompactEvent, CompactPreCompactEvent, CompactTriggeredEvent, CompactionDeltaEvent,
    CompactionEndedEvent, CompactionStartedEvent, SessionCompactedEvent,
};
use context_management_contracts::session_management::service::compact::compact_auto::events::TokenWarningStateChangedEvent;
use cordis_rs::Event;

use context_management_contracts::context::service::{
    ContextAnalyzeEvent, ContextQueryResultEvent,
};

#[test]
fn compact_events_use_slash_names() {
    assert_eq!(CompactPreCompactEvent::NAME, "pre/compact");
    assert_eq!(CompactPostCompactEvent::NAME, "post/compact");
    assert_eq!(CompactCompletedEvent::NAME, "compact/completed");
    assert_eq!(CompactTriggeredEvent::NAME, "compact/triggered");
    assert_eq!(
        CompactManualRequestedEvent::NAME,
        "compact/manual-requested"
    );
    assert_eq!(
        TokenWarningStateChangedEvent::NAME,
        "compact/token-warning-state-changed"
    );
    assert_eq!(CompactionStartedEvent::NAME, "compaction/started");
    assert_eq!(CompactionDeltaEvent::NAME, "compaction/delta");
    assert_eq!(CompactionEndedEvent::NAME, "compaction/ended");
    assert_eq!(SessionCompactedEvent::NAME, "session/compacted");
    assert_eq!(CompactBoundaryEvent::NAME, "compact/boundary");
}

#[test]
fn session_and_message_events_use_slash_names() {
    assert_eq!(SessionRevertedEvent::NAME, "session/reverted");
    assert_eq!(MessageRemovedEvent::NAME, "message/removed");
    assert_eq!(SessionMetaChangePreEvent::NAME, "pre/session-meta-change");
    assert_eq!(SessionMetaChangePostEvent::NAME, "post/session-meta-change");
    assert_eq!(SessionMetaCreateEvent::NAME, "session-meta/create");
    assert_eq!(SessionMetaResumeEvent::NAME, "session-meta/resume");
    assert_eq!(SessionMetaUpdatedEvent::NAME, "session/updated");
    assert_eq!(FileHistoryUpdatedEvent::NAME, "file-history/updated");
}

#[test]
fn context_query_waterfall_uses_the_post_query_name() {
    assert_eq!(ContextQueryResultEvent::NAME, "post/context/query");
}

#[test]
fn context_analyze_waterfall_uses_the_post_analyze_name() {
    assert_eq!(ContextAnalyzeEvent::NAME, "post/context/analyze");
}

#[test]
fn session_get_waterfall_uses_the_post_get_name() {
    assert_eq!(SessionInfoGetEvent::NAME, "post/session/get");
}
