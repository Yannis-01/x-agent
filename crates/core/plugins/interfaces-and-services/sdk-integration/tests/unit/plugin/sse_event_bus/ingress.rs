//! 接收入口的单元验证：可见性门禁、会话目录解析归属、投影落盘和拒绝路径。

use super::*;
use crate::sse_event_bus::{EventBus, EventBusOptions, EventVisibility, PublicEventCatalog};
use agent_event_journal::{EventJournal, EventView};
use agent_runtime_contracts::execution_and_scheduling::{RunId, ToolResult, ToolResultData};
use agent_runtime_contracts::services::execution_and_scheduling::events::EventVisibility as EnvelopeVisibility;
use cordis_plugin_sdk::{Event as _, Runtime};
use core_contracts::sse_event::EventRegistration;
use core_contracts::{SessionId, TurnId};
use core_runtime_services::event_scopes::{
    EventOrigin, EventScopeBinding, EventScopeRegistry, EventScopesService, ScopeObserver,
};
use std::sync::Arc;

struct FixedScopes(EventScopeBinding);

impl EventScopeRegistry for FixedScopes {
    fn process(&self) -> EventScopeBinding {
        self.0.clone()
    }
    fn workspace(&self, _: &str) -> Result<EventScopeBinding, String> {
        Ok(self.0.clone())
    }
    fn bind_session(&self, _: &str, _: &str, _: u64) -> Result<EventScopeBinding, String> {
        Err("test scope is pre-bound".into())
    }
    fn session(&self, session: &str) -> Option<EventScopeBinding> {
        (session == "s").then(|| self.0.session("s".into(), 1))
    }
    fn release_session(&self, _: &str, _: u64) {}
    fn observe(&self, _: ScopeObserver) -> Result<EventRegistration, String> {
        Err("ingress does not observe scope registration".into())
    }
}

fn scopes() -> Arc<EventScopesService> {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let namespace = context.new_event_namespace();
    let workspace = EventScopeBinding::new(
        context
            .with_event_namespace(namespace)
            .unwrap()
            .with_child_event_scope(),
        namespace,
        EventOrigin {
            workspace: Some("w".into()),
            ..Default::default()
        },
    );
    Arc::new(EventScopesService(Arc::new(FixedScopes(workspace))))
}

fn service(journal: &Arc<EventJournal>) -> SseEventBusService {
    let catalog = PublicEventCatalog::default();
    catalog
        .register("message.part.delta", EventVisibility::Workspace)
        .unwrap();
    catalog
        .register("message.part.updated", EventVisibility::Workspace)
        .unwrap();
    let bus = EventBus::new(EventBusOptions {
        journal: Some(journal.clone()),
        ..Default::default()
    })
    .unwrap();
    SseEventBusService::new(bus).with_catalog(catalog)
}

fn chunk_envelope(
    uuid: &str,
    visibility: EnvelopeVisibility,
    session: Option<&str>,
) -> EventEnvelope<ev::LlmChunkReceived> {
    let mut envelope = EventEnvelope::new(
        uuid,
        ev::LlmChunkReceivedEvent::NAME,
        "2026-12-14T00:00:00.000Z",
        ev::LlmChunkReceived {
            session_id: SessionId::from("s"),
            run_id: RunId::from("r"),
            turn_id: TurnId::from("t"),
            message_id: "msg-1".into(),
            part_id: "prt_0".into(),
            field: ev::LlmChunkField::Text,
            chunk: "你".into(),
            display_delta: None,
        },
    )
    .with_source(ev::SOURCE);
    if let Some(session) = session {
        envelope = envelope.with_session_id(session);
    }
    envelope.with_visibility(visibility)
}

#[tokio::test]
async fn public_chunk_is_journaled_in_the_bound_workspace() {
    let journal = Arc::new(EventJournal::temporary().unwrap());
    let service = service(&journal);
    let scopes = scopes();
    chunk(
        &scopes,
        &service,
        &chunk_envelope(
            "00000000-0000-7000-8000-000000000001",
            EnvelopeVisibility::Public,
            Some("s"),
        ),
    );
    let page = journal
        .read(&EventView::workspace("w".into()), 0, 8)
        .unwrap();
    assert_eq!(page.records.len(), 1);
    let record = &page.records[0];
    assert_eq!(record.event.event_type, "message.part.delta");
    assert_eq!(record.event.session_id.as_deref(), Some("s"));
    assert_eq!(record.event.payload["delta"], "你");
    assert_eq!(record.event.payload["messageID"], "msg-1");
    assert_eq!(record.event.payload["partID"], "prt_0");
    assert_eq!(record.event.payload["field"], "text");
}

#[tokio::test]
async fn internal_chunks_and_unbound_sessions_are_dropped() {
    let journal = Arc::new(EventJournal::temporary().unwrap());
    let service = service(&journal);
    let scopes = scopes();
    // 可见性不是公开：只对内，不进总线。
    chunk(
        &scopes,
        &service,
        &chunk_envelope(
            "00000000-0000-7000-8000-000000000002",
            EnvelopeVisibility::Internal,
            Some("s"),
        ),
    );
    // 会话不在宿主目录里：没有可信归属，拒绝接纳。
    let mut unbound = chunk_envelope(
        "00000000-0000-7000-8000-000000000003",
        EnvelopeVisibility::Public,
        Some("other"),
    );
    unbound.properties.session_id = SessionId::from("other");
    chunk(&scopes, &service, &unbound);
    // 外层没有会话标识：无法解析归属。
    chunk(
        &scopes,
        &service,
        &chunk_envelope(
            "00000000-0000-7000-8000-000000000004",
            EnvelopeVisibility::Public,
            None,
        ),
    );
    assert_eq!(journal.position(), 0);
}

#[tokio::test]
async fn progress_observer_only_sees_public_bound_consistent_new_records() {
    let journal = Arc::new(EventJournal::temporary().unwrap());
    let service = service(&journal);
    let scopes = scopes();
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let output = seen.clone();
    assert!(service.bind_progress(move |progress| {
        let kind = match progress {
            AcceptedProgress::Chunk(_) => "chunk",
            AcceptedProgress::Block(_) => "block",
            AcceptedProgress::ToolCompleted(_) => "complete",
        };
        output.lock().unwrap().push(kind);
    }));
    assert!(!service.bind_progress(|_| {}));
    let uuid = "00000000-0000-7000-8000-000000000010";
    let mut wrong_session = chunk_envelope(uuid, EnvelopeVisibility::Public, Some("s"));
    wrong_session.properties.session_id = SessionId::from("another");
    chunk(&scopes, &service, &wrong_session);
    chunk(
        &scopes,
        &service,
        &chunk_envelope(uuid, EnvelopeVisibility::Internal, Some("s")),
    );
    chunk(
        &scopes,
        &service,
        &chunk_envelope(uuid, EnvelopeVisibility::Public, None),
    );
    assert!(seen.lock().unwrap().is_empty());
    assert_eq!(journal.position(), 0);

    let event = chunk_envelope(uuid, EnvelopeVisibility::Public, Some("s"));
    std::thread::scope(|threads| {
        for _ in 0..8 {
            threads.spawn(|| chunk(&scopes, &service, &event));
        }
    });
    block(
        &scopes,
        &service,
        &block_envelope("00000000-0000-7000-8000-000000000011"),
    );
    tool_completed(
        &scopes,
        &service,
        &tool_completed_envelope(
            "00000000-0000-7000-8000-000000000012",
            ToolResult::Completed(ToolResultData {
                content: "done".into(),
                structured: None,
                truncated: false,
                is_error: false,
            }),
        ),
    );
    assert_eq!(journal.position(), 3);
    assert_eq!(*seen.lock().unwrap(), ["chunk", "block", "complete"]);
}

#[tokio::test]
async fn duplicate_publication_key_appends_only_one_record() {
    let journal = Arc::new(EventJournal::temporary().unwrap());
    let service = service(&journal);
    let scopes = scopes();
    for _ in 0..2 {
        chunk(
            &scopes,
            &service,
            &chunk_envelope(
                "00000000-0000-7000-8000-000000000005",
                EnvelopeVisibility::Public,
                Some("s"),
            ),
        );
    }
    assert_eq!(journal.position(), 1);
}

fn block_envelope(uuid: &str) -> EventEnvelope<ev::LlmBlockReceived> {
    EventEnvelope::new(
        uuid,
        ev::LlmBlockReceivedEvent::NAME,
        "2026-12-14T00:00:00.000Z",
        ev::LlmBlockReceived {
            session_id: SessionId::from("s"),
            run_id: RunId::from("r"),
            turn_id: TurnId::from("t"),
            block: ev::LlmBlock {
                message_id: "msg-1".into(),
                part_id: "prt_0".into(),
                started_at_ms: 1,
                ended_at_ms: Some(2),
                content: ev::LlmBlockContent::Text {
                    text: "你好".into(),
                },
            },
        },
    )
    .with_source(ev::SOURCE)
    .with_session_id("s")
    .with_visibility(ev::LlmBlockReceivedEvent::VISIBILITY)
}

fn tool_completed_envelope(uuid: &str, result: ToolResult) -> EventEnvelope<ev::ToolCallCompleted> {
    EventEnvelope::new(
        uuid,
        ev::ToolCallCompletedEvent::NAME,
        "2026-12-14T00:00:00.000Z",
        ev::ToolCallCompleted {
            session_id: SessionId::from("s"),
            run_id: RunId::from("r"),
            turn_id: TurnId::from("t"),
            call_id: "call-1".into(),
            tool: "bash".into(),
            input: serde_json::json!({}),
            block: ev::BlockLocation {
                message_id: "msg-1".into(),
                part_id: "prt_1".into(),
                started_at_ms: 1,
            },
            result,
            ended_at_ms: 2,
        },
    )
    .with_source(ev::SOURCE)
    .with_session_id("s")
    .with_visibility(ev::ToolCallCompletedEvent::VISIBILITY)
}

#[tokio::test]
async fn public_blocks_and_tool_completions_are_journaled() {
    let journal = Arc::new(EventJournal::temporary().unwrap());
    let service = service(&journal);
    let scopes = scopes();
    block(
        &scopes,
        &service,
        &block_envelope("00000000-0000-7000-8000-000000000006"),
    );
    tool_completed(
        &scopes,
        &service,
        &tool_completed_envelope(
            "00000000-0000-7000-8000-000000000007",
            ToolResult::Completed(ToolResultData {
                content: "done".into(),
                structured: None,
                truncated: false,
                is_error: false,
            }),
        ),
    );
    let page = journal
        .read(&EventView::workspace("w".into()), 0, 8)
        .unwrap();
    assert_eq!(page.records.len(), 2);
    assert!(
        page.records
            .iter()
            .all(|record| record.event.event_type == "message.part.updated")
    );
    assert_eq!(page.records[0].event.payload["part"]["text"], "你好");
    assert_eq!(
        page.records[1].event.payload["part"]["state"]["status"],
        "completed"
    );
}

#[tokio::test]
async fn unrenderable_tool_results_are_not_journaled() {
    let journal = Arc::new(EventJournal::temporary().unwrap());
    let service = service(&journal);
    let scopes = scopes();
    tool_completed(
        &scopes,
        &service,
        &tool_completed_envelope("00000000-0000-7000-8000-000000000008", ToolResult::Skipped),
    );
    assert_eq!(journal.position(), 0);
}
