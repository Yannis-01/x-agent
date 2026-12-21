//! session-meta 插件内会话事实索引的单元测试；由 `src/plugin/codeagent/session_meta.rs` 挂入。
//!
//! 事实索引是 `session.updated` 增量信封外层标签的数据源：目录、创建时刻与父子关系在
//! 构造信封前取好，读侧翻译 `info` 时带出。取值口径与旧公开投影闭包维护的登记表一致
//! （创建时刻取登记时刻、恢复取转录记录时间，缺失取登记时刻）。

use super::*;
use context_management_contracts::session::session::SessionRestoreSource;
use context_management_contracts::session_facts_tags;
use std::path::{Path, PathBuf};

fn created_envelope(session: &str, parent: Option<&str>) -> EventEnvelope<SessionCreatedPayload> {
    EventEnvelope::new(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e41",
        SessionCreatedEvent::NAME,
        "2026-12-17T00:00:00.000Z",
        SessionCreatedPayload {
            cwd: PathBuf::from("/proj"),
            params: BTreeMap::new(),
            parent_session_id: parent.map(SessionId::from),
            parent_type: match parent {
                Some(_) => ParentType::Parent,
                None => ParentType::Root,
            },
        },
    )
    .with_session_id(session)
}

fn restored_envelope(
    session: &str,
    created_at: Option<u64>,
) -> EventEnvelope<SessionStateRestoredPayload> {
    EventEnvelope::new(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e42",
        SessionStateRestoredEvent::NAME,
        "2026-12-17T00:00:00.000Z",
        SessionStateRestoredPayload {
            source: SessionRestoreSource::Open,
            cwd: PathBuf::from("/restored"),
            created_at,
            parent_session_id: Some(SessionId::from("parent")),
            parent_type: None,
        },
    )
    .with_session_id(session)
}

#[test]
fn created_events_record_directory_parent_and_registration_time() {
    let index = SessionFactsIndex::default();
    index.record_created(&created_envelope("child", Some("parent")));
    let tags = index.tags(&SessionId::from("child"));
    assert_eq!(
        tags.get(session_facts_tags::DIRECTORY),
        Some(&"/proj".to_owned())
    );
    let created_at = tags
        .get(session_facts_tags::CREATED_AT)
        .expect("registration time is recorded");
    assert!(created_at.parse::<u64>().is_ok());
    assert_eq!(
        tags.get(session_facts_tags::PARENT_SESSION_ID),
        Some(&"parent".to_owned())
    );
    assert_eq!(
        tags.get(session_facts_tags::PARENT_TYPE),
        Some(&"parent".to_owned())
    );
}

#[test]
fn created_events_without_parent_leave_the_parent_tags_out() {
    let index = SessionFactsIndex::default();
    index.record_created(&created_envelope("root", None));
    let tags = index.tags(&SessionId::from("root"));
    assert_eq!(
        tags.get(session_facts_tags::DIRECTORY),
        Some(&"/proj".to_owned())
    );
    assert!(tags.get(session_facts_tags::PARENT_SESSION_ID).is_none());
    // 形态仍按载荷记录（与旧登记表同口径）；无父会话时读侧不带出 `parentID` / `parentType`。
    assert_eq!(
        tags.get(session_facts_tags::PARENT_TYPE),
        Some(&"root".to_owned())
    );
}

#[test]
fn restored_events_prefer_the_transcript_creation_time() {
    let index = SessionFactsIndex::default();
    index.record_restored(&restored_envelope("resumed", Some(1700000000000)));
    let tags = index.tags(&SessionId::from("resumed"));
    assert_eq!(
        tags.get(session_facts_tags::DIRECTORY),
        Some(&"/restored".to_owned())
    );
    assert_eq!(
        tags.get(session_facts_tags::CREATED_AT),
        Some(&"1700000000000".to_owned())
    );
    // 转录没有可靠创建时间时取登记时刻，而不是把 0 当作事实。
    index.record_restored(&restored_envelope("fresh", Some(0)));
    let tags = index.tags(&SessionId::from("fresh"));
    assert_ne!(
        tags.get(session_facts_tags::CREATED_AT),
        Some(&"0".to_owned())
    );
}

#[test]
fn unregistered_sessions_have_no_tags() {
    let index = SessionFactsIndex::default();
    assert!(index.tags(&SessionId::from("unknown")).is_empty());
}

#[test]
fn remove_clears_session_facts() {
    let index = SessionFactsIndex::default();
    let session = SessionId::from("closed");
    index.record_created(&created_envelope("closed", Some("parent")));
    assert!(!index.tags(&session).is_empty());

    index.remove(&session);

    assert!(index.tags(&session).is_empty());
}

/// 目录切换只更新已登记会话的目录标签，创建时刻与父子事实保持不变。
#[test]
fn directory_changes_update_registered_sessions_only() {
    let index = SessionFactsIndex::default();
    index.record_created(&created_envelope("child", Some("parent")));
    let before = index.tags(&SessionId::from("child"));
    let created_at = before
        .get(session_facts_tags::CREATED_AT)
        .cloned()
        .expect("created_at is recorded");

    index.record_directory(&SessionId::from("child"), Path::new("/moved"));

    let tags = index.tags(&SessionId::from("child"));
    assert_eq!(
        tags.get(session_facts_tags::DIRECTORY),
        Some(&"/moved".to_owned())
    );
    assert_eq!(tags.get(session_facts_tags::CREATED_AT), Some(&created_at));
    assert_eq!(
        tags.get(session_facts_tags::PARENT_SESSION_ID),
        Some(&"parent".to_owned())
    );
    assert_eq!(
        tags.get(session_facts_tags::PARENT_TYPE),
        Some(&"parent".to_owned())
    );

    index.record_directory(&SessionId::from("unknown"), Path::new("/moved"));
    assert!(index.tags(&SessionId::from("unknown")).is_empty());
}
