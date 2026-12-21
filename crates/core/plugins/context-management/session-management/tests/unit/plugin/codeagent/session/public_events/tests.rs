//! 会话显示事实登记表与注册器登记的行为测试。
//!
//! 旧闭包投影的载荷整形测试已随路径删除：整形现在在读侧的 conversions 表
//! （`sdk-integration` 的 `session_management.rs` 单测覆盖）。这里覆盖发射侧的
//! 状态依赖事实——登记、标题观察、父子消息与关闭/删除后的保留窗口。

use super::*;
use crate::plugin::codeagent::session::session_facts::{self, DEFAULT_TITLE, SessionFactsCache};
use context_management_contracts::session::service::message_notification::{
    MessageBodyUpdatedEvent, MessageTextPartEvent,
};
use context_management_contracts::session::service::session_meta::SessionMetaUpdatedEvent;
use context_management_contracts::session::service::session_meta_cwd::events::SessionCwdChangeEvent;
use context_management_contracts::session::service::session_revert::events::SessionRevertedEvent;
use context_management_contracts::session::service::{
    MessageCreatedEvent, SessionClosedEvent, SessionDeletedEvent,
};
use context_management_contracts::session::session::SessionCreatedPayload;
use context_management_contracts::session::session::SessionStateRestoredPayload;
use context_management_contracts::session::session_meta::SessionMetaUpdatedPayload;
use context_management_contracts::session::session_meta_cwd::{
    CwdChangeKind, SessionCwdChangePayload,
};

use context_management_contracts::context::context_usage::ContextUsageEvent;
use context_management_contracts::session::service::file_backup::events::FileHistoryUpdatedEvent;
use context_management_contracts::session::service::session_meta::SessionMetaUpdatedEvent as MetaEvent;
use context_management_contracts::session_management::service::compact::{
    CompactBoundaryEvent, CompactionDeltaEvent, CompactionEndedEvent, CompactionStartedEvent,
    SessionCompactedEvent,
};
use context_management_contracts::{EventEnvelope, SessionId, session_facts_tags};
use cordis_plugin_sdk::{Event as _, Runtime};
use core_runtime_services::public_events::EventVisibility;
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Arc;

const SESSION: &str = "s";

fn created_payload(title: Option<&str>) -> SessionCreatedPayload {
    let mut params = BTreeMap::new();
    if let Some(title) = title {
        params.insert("title".to_owned(), json!(title));
    }
    SessionCreatedPayload {
        cwd: std::path::PathBuf::from("/proj"),
        params,
        parent_session_id: None,
        parent_type: context_management_contracts::session::ParentType::Root,
    }
}

fn restored_payload(created_at: Option<u64>) -> SessionStateRestoredPayload {
    SessionStateRestoredPayload {
        source: context_management_contracts::session::session::SessionRestoreSource::Open,
        cwd: std::path::PathBuf::from("/proj"),
        created_at,
        parent_session_id: None,
        parent_type: None,
    }
}

/// 一次登记覆盖：目录、创建时刻、请求标题与父消息的后续可查。
#[test]
fn created_registration_records_facts_and_requested_title() {
    let cache = SessionFactsCache::default();
    session_facts::record_created(
        &cache,
        &EventEnvelope::new(
            "0192f0a1-0000-7000-8000-00000000a001",
            SessionCreatedEvent::NAME,
            "2026-12-18T00:00:00.000Z",
            created_payload(Some("我的会话")),
        )
        .with_session_id(SESSION),
    );
    let facts = cache.facts(SESSION).expect("facts registered");
    assert_eq!(facts.directory, "/proj");
    assert_eq!(cache.title(SESSION).as_deref(), Some("我的会话"));
    // 创建后助手消息还没有父消息：没有用户输入可归属。
    assert_eq!(cache.parent_for_assistant(SESSION), None);

    session_facts::record_created(
        &cache,
        &EventEnvelope::new(
            "0192f0a1-0000-7000-8000-00000000a002",
            SessionCreatedEvent::NAME,
            "2026-12-18T00:00:01.000Z",
            created_payload(None),
        )
        .with_session_id("bare"),
    );
    // 没有请求标题时登记默认标题，关闭/删除通知据此补齐 `info.title`。
    assert_eq!(cache.title("bare").as_deref(), Some(DEFAULT_TITLE));
}

/// 恢复登记：创建时刻取转录记录，缺失时取登记时刻。
#[test]
fn restored_registration_takes_transcript_creation_time() {
    let cache = SessionFactsCache::default();
    session_facts::record_restored(
        &cache,
        &EventEnvelope::new(
            "0192f0a1-0000-7000-8000-00000000a003",
            SessionStateRestoredEvent::NAME,
            "2026-12-18T00:00:00.000Z",
            restored_payload(Some(123456)),
        )
        .with_session_id(SESSION),
    );
    let facts = cache.facts(SESSION).expect("facts registered");
    assert_eq!(facts.created_at, 123456.0);

    session_facts::record_restored(
        &cache,
        &EventEnvelope::new(
            "0192f0a1-0000-7000-8000-00000000a004",
            SessionStateRestoredEvent::NAME,
            "2026-12-18T00:00:00.000Z",
            restored_payload(None),
        )
        .with_session_id("fallback"),
    );
    let fallback = cache.facts("fallback").expect("facts registered");
    assert!(fallback.created_at > 0.0);
}

/// 标题观察器：session-meta 的元数据更新刷新登记表的显示标题。
#[tokio::test]
async fn meta_title_observer_refreshes_display_title() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let cache = Arc::new(SessionFactsCache::default());
    session_facts::record_created(
        &cache,
        &EventEnvelope::new(
            "0192f0a1-0000-7000-8000-00000000a005",
            SessionCreatedEvent::NAME,
            "2026-12-18T00:00:00.000Z",
            created_payload(Some("旧标题")),
        )
        .with_session_id(SESSION),
    );
    // 观察器登记在插件上下文上；与生产同构，元数据事件也从同一上下文发射。
    let observe = Arc::clone(&cache);
    let (tx, rx) = tokio::sync::oneshot::channel();
    let tx = Arc::new(tokio::sync::Mutex::new(Some(tx)));
    root.spawn(
        cordis_plugin_sdk::PreparedPlugin::prepare(
            cordis_plugin_sdk::sdk::FunctionPlugin::new(
                "observe-meta-title",
                move |ctx: cordis_plugin_sdk::PluginRunContext, _: Arc<()>| {
                    let observe = observe.clone();
                    let tx = Arc::clone(&tx);
                    async move {
                        session_facts::observe_meta_title(&ctx, observe)?;
                        if let Some(tx) = tx.lock().await.take() {
                            let _ = tx.send(ctx.context().clone());
                        }
                        Ok::<(), std::io::Error>(())
                    }
                },
            ),
            (),
        )
        .unwrap(),
    )
    .await
    .unwrap();
    let plugin_ctx = rx.await.unwrap();
    plugin_ctx
        .parallel::<SessionMetaUpdatedEvent>(
            EventEnvelope::new(
                "0192f0a1-0000-7000-8000-00000000a006",
                SessionMetaUpdatedEvent::NAME,
                "2026-12-18T00:00:01.000Z",
                SessionMetaUpdatedPayload {
                    transcript_revision: 1,
                    metadata_projection_revision: 1,
                    projection_version: 1,
                    title: "新标题".into(),
                    changed_entries: Vec::new(),
                },
            )
            .with_session_id(SESSION),
        )
        .await
        .unwrap();
    assert_eq!(cache.title(SESSION).as_deref(), Some("新标题"));
}

/// 目录观察器：session/cwd_change 同步刷新登记表的目录与显示标签，保留其它事实。
#[tokio::test]
async fn cwd_observer_refreshes_directory_and_keeps_other_facts() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let cache = Arc::new(SessionFactsCache::default());
    session_facts::record_created(
        &cache,
        &EventEnvelope::new(
            "0192f0a1-0000-7000-8000-00000000a00a",
            SessionCreatedEvent::NAME,
            "2026-12-18T00:00:00.000Z",
            created_payload(Some("旧标题")),
        )
        .with_session_id(SESSION),
    );
    let observe = Arc::clone(&cache);
    let (tx, rx) = tokio::sync::oneshot::channel();
    let tx = Arc::new(tokio::sync::Mutex::new(Some(tx)));
    root.spawn(
        cordis_plugin_sdk::PreparedPlugin::prepare(
            cordis_plugin_sdk::sdk::FunctionPlugin::new(
                "observe-cwd-change",
                move |ctx: cordis_plugin_sdk::PluginRunContext, _: Arc<()>| {
                    let observe = observe.clone();
                    let tx = Arc::clone(&tx);
                    async move {
                        session_facts::observe_cwd_changes(&ctx, observe)?;
                        if let Some(tx) = tx.lock().await.take() {
                            let _ = tx.send(ctx.context().clone());
                        }
                        Ok::<(), std::io::Error>(())
                    }
                },
            ),
            (),
        )
        .unwrap(),
    )
    .await
    .unwrap();
    let plugin_ctx = rx.await.unwrap();
    plugin_ctx
        .parallel::<SessionCwdChangeEvent>(
            EventEnvelope::new(
                "0192f0a1-0000-7000-8000-00000000a00b",
                SessionCwdChangeEvent::NAME,
                "2026-12-18T00:00:01.000Z",
                SessionCwdChangePayload {
                    kind: CwdChangeKind::SessionDirectory,
                    previous_directory: "/proj".into(),
                    directory: "/moved".into(),
                    trusted: true,
                },
            )
            .with_session_id(SESSION),
        )
        .await
        .unwrap();
    let facts = cache.facts(SESSION).expect("facts still registered");
    assert_eq!(facts.directory, "/moved");
    assert_eq!(cache.title(SESSION).as_deref(), Some("旧标题"));
    let tags = session_facts::session_display_tags(&cache, &SessionId::new(SESSION));
    assert_eq!(
        tags.get(session_facts_tags::DIRECTORY).map(String::as_str),
        Some("/moved")
    );
    assert!(tags.contains_key(session_facts_tags::CREATED_AT));

    plugin_ctx
        .parallel::<SessionCwdChangeEvent>(
            EventEnvelope::new(
                "0192f0a1-0000-7000-8000-00000000a00c",
                SessionCwdChangeEvent::NAME,
                "2026-12-18T00:00:02.000Z",
                SessionCwdChangePayload {
                    kind: CwdChangeKind::SessionDirectory,
                    previous_directory: "/moved".into(),
                    directory: "/other".into(),
                    trusted: true,
                },
            )
            .with_session_id("unknown"),
        )
        .await
        .unwrap();
    assert!(cache.facts("unknown").is_none());
}

/// 用户输入记为父消息：之后的助手消息以它为父消息。
#[test]
fn user_messages_become_the_assistant_parent() {
    let cache = SessionFactsCache::default();
    // 登记过的会话才接受消息归属：note_user_message 只更新已有条目。
    session_facts::record_created(
        &cache,
        &EventEnvelope::new(
            "0192f0a1-0000-7000-8000-00000000a009",
            SessionCreatedEvent::NAME,
            "2026-12-18T00:00:00.000Z",
            created_payload(None),
        )
        .with_session_id(SESSION),
    );
    cache.note_user_message(SESSION, "u-1");
    assert_eq!(cache.parent_for_assistant(SESSION).as_deref(), Some("u-1"));
    cache.note_user_message(SESSION, "u-2");
    assert_eq!(cache.parent_for_assistant(SESSION).as_deref(), Some("u-2"));
    // 没登记过的会话没有父消息事实。
    assert_eq!(cache.parent_for_assistant("unknown"), None);
}

/// 关闭保留显示信息；删除丢弃。关闭后的条目超过保留窗口才被清理。
#[test]
fn close_retains_facts_for_the_following_delete_notice() {
    let cache = SessionFactsCache::default();
    session_facts::record_created(
        &cache,
        &EventEnvelope::new(
            "0192f0a1-0000-7000-8000-00000000a007",
            SessionCreatedEvent::NAME,
            "2026-12-18T00:00:00.000Z",
            created_payload(Some("保留标题")),
        )
        .with_session_id(SESSION),
    );
    cache.close(SESSION);
    // 关闭后紧接着的删除通知仍能取到标题与目录。
    assert!(cache.facts(SESSION).is_some());
    assert_eq!(cache.title(SESSION).as_deref(), Some("保留标题"));
    cache.remove(SESSION);
    assert!(cache.facts(SESSION).is_none());
    assert!(cache.title(SESSION).is_none());
}

/// 外层标签只带登记到的事实：目录、创建时刻、标题；没有登记过的会话给空表。
#[test]
fn display_tags_carry_registered_facts_only() {
    let cache = SessionFactsCache::default();
    session_facts::record_created(
        &cache,
        &EventEnvelope::new(
            "0192f0a1-0000-7000-8000-00000000a008",
            SessionCreatedEvent::NAME,
            "2026-12-18T00:00:00.000Z",
            created_payload(Some("标签标题")),
        )
        .with_session_id(SESSION),
    );
    let tags = session_facts::session_display_tags(&cache, &SessionId::new(SESSION));
    assert_eq!(
        tags.get(session_facts_tags::DIRECTORY).map(String::as_str),
        Some("/proj")
    );
    assert_eq!(
        tags.get(session_facts_tags::TITLE).map(String::as_str),
        Some("标签标题")
    );
    assert!(tags.contains_key(session_facts_tags::CREATED_AT));
    assert!(!tags.contains_key(session_facts_tags::PARENT_SESSION_ID));

    let empty = session_facts::session_display_tags(&cache, &SessionId::new("unknown"));
    assert!(empty.is_empty());
}

/// 全部映射按注册器形态声明：领域名即唯一输出口，实例级折算为工作区可见。
#[test]
fn mappings_declare_domain_event_names_at_instance_level() {
    let mappings = mappings();
    let expected = [
        SessionCreatedEvent::NAME,
        SessionClosedEvent::NAME,
        SessionDeletedEvent::NAME,
        MessageCreatedEvent::NAME,
        MessageTextPartEvent::NAME,
        MessageBodyUpdatedEvent::NAME,
        MessageRemovedEvent::NAME,
        SessionCompactedEvent::NAME,
        SessionRevertedEvent::NAME,
        FileHistoryUpdatedEvent::NAME,
        MetaEvent::NAME,
        ContextUsageEvent::NAME,
        CompactBoundaryEvent::NAME,
        CompactionEndedEvent::NAME,
        CompactionStartedEvent::NAME,
        CompactionDeltaEvent::NAME,
    ];
    assert_eq!(mappings.len(), expected.len());
    for (mapping, name) in mappings.iter().zip(expected) {
        assert_eq!(mapping.outputs(), &[name]);
        assert_eq!(mapping.visibility(), EventVisibility::Workspace);
    }
}
