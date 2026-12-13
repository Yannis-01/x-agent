use super::*;
use core_runtime_services::runtime_public_events::{RuntimePublicEvent, RuntimePublicEvents};

use agent_event_journal::{EventJournal, EventView};
use cordis_plugin_sdk::ListenerOptions;
use core_contracts::sse_event::{EventAppendError, EventRegistration};
use core_runtime_services::event_scopes::{
    EventOrigin, EventScopeBinding, EventScopeRegistry, EventScopesService, PublicEventRequest,
    PublicEventRequested, ScopeObserver,
};

fn project(
    event: &RuntimePublicEvent,
) -> Result<Option<core_contracts::sse_event::EventAppendInput>, EventAppendError> {
    let (event_type, session, payload) = match event {
        RuntimePublicEvent::Chunk(event) => (
            "message.part.delta",
            event.session_id.to_string(),
            serde_json::json!({"delta": event.chunk}),
        ),
        RuntimePublicEvent::Block(event) => (
            "message.part.updated",
            event.session_id.to_string(),
            serde_json::json!({"part": event.block.part_id}),
        ),
        RuntimePublicEvent::ToolCompleted(event) => (
            "message.part.updated",
            event.session_id.to_string(),
            serde_json::json!({"callID": event.call_id}),
        ),
        RuntimePublicEvent::ToolProgress(event) => (
            "session.next.tool.progress",
            event.session_id.to_string(),
            serde_json::json!({"callID": event.call_id}),
        ),
        RuntimePublicEvent::FileEdited(event) => (
            "file.edited",
            event.session_id.to_string(),
            serde_json::json!({"callID": event.call_id, "path": event.path}),
        ),
        RuntimePublicEvent::FileWatcherUpdated(event) => (
            "file.watcher.updated",
            event.session_id.to_string(),
            serde_json::json!({"callID": event.call_id, "path": event.path}),
        ),
    };
    Ok(Some(core_contracts::sse_event::EventAppendInput::new(
        event_type,
        Some(session),
        payload,
    )))
}

struct FixedScopes(EventScopeBinding);

impl EventScopeRegistry for FixedScopes {
    fn process(&self) -> EventScopeBinding {
        self.0.clone()
    }
    fn workspace(&self, _: &str) -> Result<EventScopeBinding, String> {
        Ok(self.0.clone())
    }
    fn bind_session(&self, _: &str, _: &str, _: u64) -> Result<EventScopeBinding, String> {
        Err("business owner must bind before this test".into())
    }
    fn session(&self, session: &str) -> Option<EventScopeBinding> {
        (session == "s").then(|| self.0.session(session.into(), 1))
    }
    fn release_session(&self, _: &str, _: u64) {}
    fn observe(&self, _: ScopeObserver) -> Result<EventRegistration, String> {
        Err("test bridge is installed explicitly".into())
    }
}

async fn run_public(
    chunks: fn() -> Vec<Chunk>,
    fail: bool,
) -> (Arc<EventJournal>, Vec<EventOrigin>, LoopReport, bool) {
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
            workspace: Some("workspace".into()),
            ..Default::default()
        },
    );
    let journal = Arc::new(EventJournal::temporary().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    let writer = journal.clone();
    let owner = runtime
        .context()
        .inject("test.public-events", InjectSpec::none(), move |ctx| {
            let workspace = workspace.clone();
            let sink = sink.clone();
            let writer = writer.clone();
            async move {
                // 测试仅提供领域投影端口，wire 形状由宿主投影测试覆盖。
                ctx.provide(Arc::new(RuntimePublicEvents {
                    project: std::sync::Arc::new(project),
                }))
                .unwrap();
                ctx.provide(Arc::new(EventScopesService(Arc::new(FixedScopes(
                    workspace.clone(),
                )))))
                .unwrap();
                ctx.with_event_namespace(namespace)
                    .unwrap()
                    .with_event_scope(workspace.scope().clone())
                    .unwrap()
                    .on(Listener::<PublicEventRequested>::observer_sync(
                        move |_, request: PublicEventRequest| {
                            sink.lock().unwrap().push(request.origin.clone());
                            let receipt = if fail {
                                Err(EventAppendError::Unavailable)
                            } else {
                                writer
                                    .append(
                                        request.origin.workspace.clone(),
                                        request.publication_key.clone(),
                                        request.issued_at,
                                        request.input.clone(),
                                    )
                                    .map_err(|_| EventAppendError::Unavailable)
                            };
                            request.acknowledge(receipt);
                            Ok(())
                        },
                    )
                    .options(ListenerOptions::scoped()))
                    .unwrap();
                Ok::<(), std::io::Error>(())
            }
        })
        .await
        .unwrap();
    owner.ready().await.unwrap();
    publish_model(&runtime, model_with(chunks)).await;
    loop_services::publish_session_backed_context(&runtime).await;
    let (ctx, _fiber) = loop_context(
        &runtime,
        InjectSpec::none()
            .require::<LlmRuntimeService>()
            .require::<loop_services::ContextService>()
            .require::<loop_services::SessionService>()
            .require::<EventScopesService>()
            .require::<RuntimePublicEvents>(),
    )
    .await;
    let input = limited(turn_cap());
    let cancellation = input.cancellation.clone();
    let report = LoopEngine::new()
        .with_plugin_ctx(ctx)
        .create(input)
        .unwrap()
        .run()
        .await;
    let origins = seen.lock().unwrap().clone();
    (journal, origins, report, cancellation.is_cancelled())
}

#[tokio::test]
async fn model_deltas_are_durable_in_the_owning_turn_and_agent_scope() {
    let (journal, origins, report, cancelled) = run_public(text_stream, false).await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert!(!cancelled);
    let page = journal
        .read(&EventView::workspace("workspace".into()), 0, 64)
        .unwrap();
    let deltas: Vec<_> = page
        .records
        .iter()
        .filter(|record| record.event.event_type == "message.part.delta")
        .collect();
    assert_eq!(deltas.len(), 2);
    assert_eq!(deltas[0].event.payload["delta"], "hello ");
    assert_eq!(deltas[1].event.payload["delta"], "world");
    assert!(
        origins
            .iter()
            .all(|origin| origin.workspace.as_deref() == Some("workspace")
                && origin.session.as_deref() == Some("s")
                && origin.execution.as_deref() == Some("r")
                && origin.agent.as_deref() == Some("a")
                && origin.turn.as_ref().is_some_and(|turn| !turn.is_empty()))
    );
    assert!(
        journal
            .read(&EventView::workspace("other".into()), 0, 64)
            .unwrap()
            .records
            .is_empty()
    );
}

#[tokio::test]
async fn failed_public_event_persistence_cancels_the_run() {
    let (journal, origins, report, cancelled) = run_public(text_stream, true).await;
    assert!(cancelled);
    assert_ne!(report.outcome, LoopOutcome::Completed);
    assert!(!origins.is_empty());
    assert_eq!(journal.position(), 0);
}

#[tokio::test]
async fn tool_completion_carries_the_tool_child_scope() {
    let (journal, origins, _, _) = run_public(reasoning_and_tool_stream, false).await;
    assert!(origins.iter().any(|origin| origin.tool.is_some()
        && origin.agent.as_deref() == Some("a")
        && origin.session.as_deref() == Some("s")));
    assert!(journal.position() > 0);
}
