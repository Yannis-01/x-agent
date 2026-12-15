use super::*;
use cordis_plugin_sdk::{InjectSpec, Listener, ListenerOptions};
use core_contracts::sse_event::{
    EventAppendError, EventAppendInput, EventAppendReceipt, EventRegistration, ServerEvent,
};
use core_runtime_services::event_scopes::{
    EventOrigin, EventScopeBinding, EventScopeRegistry, PublicEventRequest, PublicEventRequested,
    ScopeObserver,
};
use std::sync::{Arc, Mutex};

fn addressed_request() -> CallContext {
    let mut request = CallContext::new(
        "run-1".into(),
        "run-1".into(),
        std::time::Instant::now() + std::time::Duration::from_secs(5),
        "subject".into(),
    );
    request.session_id = Some("session".into());
    request.turn_id = Some("turn-1".into());
    request.agent_instance_id = Some("runtime-1-i1".into());
    request
}

/// Host projection: the wire name comes from the host, keyed by the variant.
fn project(event: &RuntimePublicEvent) -> Result<Option<EventAppendInput>, EventAppendError> {
    let (event_type, edit) = match event {
        RuntimePublicEvent::FileEdited(edit) => ("file.edited", edit),
        RuntimePublicEvent::FileWatcherUpdated(edit) => ("file.watcher.updated", edit),
        _ => return Ok(None),
    };
    Ok(Some(EventAppendInput::new(
        event_type,
        Some(edit.session_id.to_string()),
        serde_json::json!({ "callID": edit.call_id, "path": edit.path }),
    )))
}

fn accepted(request: &PublicEventRequest) -> EventAppendReceipt {
    EventAppendReceipt {
        event: ServerEvent {
            id: "test:1".into(),
            sequence: 1,
            event_type: request.input.event_type.clone(),
            session_id: request.input.session_id.clone(),
            parent_session_id: None,
            payload: request.input.payload.clone(),
            created_at: String::new(),
        },
    }
}

struct SessionScopes(EventScopeBinding);

impl EventScopeRegistry for SessionScopes {
    fn process(&self) -> EventScopeBinding {
        self.0.clone()
    }
    fn workspace(&self, _: &str) -> Result<EventScopeBinding, String> {
        Ok(self.0.clone())
    }
    fn bind_session(&self, _: &str, _: &str, _: u64) -> Result<EventScopeBinding, String> {
        Err("the business owner binds sessions".into())
    }
    fn session(&self, session: &str) -> Option<EventScopeBinding> {
        (session == "session").then(|| self.0.session(session.into(), 1))
    }
    fn release_session(&self, _: &str, _: u64) {}
    fn observe(&self, _: ScopeObserver) -> Result<EventRegistration, String> {
        Err("the test installs its bridge explicitly".into())
    }
}

type Seen = Arc<Mutex<Vec<(EventOrigin, String, serde_json::Value)>>>;

/// One runtime with the publication services installed and a session scope bound.
async fn host(fail: bool) -> (cordis_plugin_sdk::Context, Seen) {
    let runtime = cordis_plugin_sdk::Runtime::new(tokio::runtime::Handle::current());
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
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let scope = workspace.scope().clone();
    let owner = context
        .inject(
            "test.file-edit-public-events",
            InjectSpec::none(),
            move |ctx| {
                let workspace = workspace.clone();
                let sink = sink.clone();
                let scope = scope.clone();
                async move {
                    ctx.provide(Arc::new(RuntimePublicEvents {
                        project: std::sync::Arc::new(project),
                    }))
                    .unwrap();
                    ctx.provide(Arc::new(EventScopesService(Arc::new(SessionScopes(
                        workspace.clone(),
                    )))))
                    .unwrap();
                    ctx.with_event_namespace(namespace)
                        .unwrap()
                        .with_event_scope(scope)
                        .unwrap()
                        .on(Listener::<PublicEventRequested>::observer_sync(
                            move |_, request: PublicEventRequest| {
                                sink.lock().unwrap().push((
                                    request.origin.clone(),
                                    request.input.event_type.clone(),
                                    request.input.payload.clone(),
                                ));
                                request.acknowledge(if fail {
                                    Err(EventAppendError::Unavailable)
                                } else {
                                    Ok(accepted(&request))
                                });
                                Ok(())
                            },
                        )
                        .options(ListenerOptions::scoped()))
                        .unwrap();
                    Ok::<(), std::io::Error>(())
                }
            },
        )
        .await
        .unwrap();
    owner.ready().await.unwrap();
    (context, seen)
}

fn created() -> ToolFileEdit {
    ToolFileEdit::Created {
        path: "C:/work/a.txt".into(),
    }
}

#[tokio::test]
async fn one_change_publishes_both_events_under_the_tool_scope() {
    let (context, seen) = host(false).await;

    let published = publish_file_edit(
        &context,
        &addressed_request(),
        "call-1",
        "run-1",
        "Write",
        &created(),
    );

    assert_eq!(published, 2, "file.edited and file.watcher.updated");
    let seen = seen.lock().unwrap();
    assert_eq!(seen[0].1, "file.edited");
    assert_eq!(seen[1].1, "file.watcher.updated");
    // The second event must not land on the scope the first event closed.
    let origin = &seen[1].0;
    assert_eq!(origin.session.as_deref(), Some("session"));
    assert_eq!(origin.turn.as_deref(), Some("turn-1"));
    assert_eq!(origin.execution.as_deref(), Some("run-1"));
    assert_eq!(origin.agent.as_deref(), Some("runtime-1-i1"));
    assert_eq!(origin.tool.as_deref(), Some("call-1"));
}

#[tokio::test]
async fn a_change_without_a_call_position_publishes_nothing() {
    let (context, seen) = host(false).await;
    for missing in ["turn", "agent"] {
        let mut request = addressed_request();
        match missing {
            "turn" => request.turn_id = None,
            _ => request.agent_instance_id = None,
        }
        assert_eq!(
            publish_file_edit(&context, &request, "call-1", "run-1", "Write", &created()),
            0,
            "{missing} is required to publish"
        );
    }
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_change_for_an_unbound_session_publishes_nothing() {
    let (context, seen) = host(false).await;
    let mut request = addressed_request();
    request.session_id = Some("other-session".into());

    assert_eq!(
        publish_file_edit(&context, &request, "call-1", "run-1", "Write", &created()),
        0
    );
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_failed_write_is_reported_not_counted_as_published() {
    let (context, seen) = host(true).await;

    let published = publish_file_edit(
        &context,
        &addressed_request(),
        "call-1",
        "run-1",
        "Write",
        &created(),
    );

    assert_eq!(published, 0);
    assert_eq!(seen.lock().unwrap().len(), 2, "both were attempted");
}
