use super::*;
use cordis_plugin_sdk::{InjectSpec, Listener, ListenerOptions};
use core_contracts::sse_event::{
    EventAppendError, EventAppendInput, EventAppendReceipt, EventRegistration, ServerEvent,
};
use core_runtime_services::event_scopes::{
    EventOrigin, EventScopeBinding, EventScopeRegistry, PublicEventRequest, PublicEventRequested,
    ScopeObserver,
};
use core_runtime_services::runtime_public_events::{RuntimePublicEvent, RuntimePublicEvents};
use std::sync::{Arc, Mutex};

#[test]
fn fields_are_read_from_the_tool_report() {
    let fields = ProgressFields::parse(&serde_json::json!({
        "output": "new\n",
        "fullOutput": "old\nnew\n",
        "elapsedTime": 1.5,
        "lineCount": 2,
        "byteCount": 8,
    }))
    .unwrap();
    assert_eq!(fields.output, "new\n");
    assert_eq!(fields.full_output, "old\nnew\n");
    assert_eq!(fields.elapsed_time, 1.5);
    assert_eq!(fields.line_count, 2);
    assert_eq!(fields.byte_count, 8);
}

#[test]
fn a_report_missing_one_of_the_five_fields_is_not_published() {
    for key in [
        "output",
        "fullOutput",
        "elapsedTime",
        "lineCount",
        "byteCount",
    ] {
        let mut delta = serde_json::json!({
            "output": "new\n",
            "fullOutput": "old\nnew\n",
            "elapsedTime": 1.5,
            "lineCount": 2,
            "byteCount": 8,
        });
        delta.as_object_mut().unwrap().remove(key);
        assert!(ProgressFields::parse(&delta).is_none(), "{key} is required");
    }
}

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
    request.tool_message_id = Some("msg-1".into());
    request
}

fn fields() -> ProgressFields {
    ProgressFields {
        output: "new\n".into(),
        full_output: "old\nnew\n".into(),
        elapsed_time: 1.5,
        line_count: 2,
        byte_count: 8,
    }
}

fn runtime() -> cordis_plugin_sdk::Runtime {
    cordis_plugin_sdk::Runtime::new(tokio::runtime::Handle::current())
}

fn project_progress(
    event: &RuntimePublicEvent,
) -> Result<Option<EventAppendInput>, EventAppendError> {
    let RuntimePublicEvent::ToolProgress(event) = event else {
        return Ok(None);
    };
    Ok(Some(EventAppendInput::new(
        "session.next.tool.progress",
        Some(event.session_id.to_string()),
        serde_json::json!({
            "messageID": event.message_id,
            "callID": event.call_id,
            "output": event.output,
        }),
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

/// One runtime with the publication services installed and a session scope bound.
async fn host(
    fail: bool,
) -> (
    cordis_plugin_sdk::Context,
    Arc<Mutex<Vec<(EventOrigin, String, serde_json::Value)>>>,
) {
    let runtime = runtime();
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
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    let scope = workspace.scope().clone();
    let owner = context
        .inject(
            "test.progress-public-events",
            InjectSpec::none(),
            move |ctx| {
                let workspace = workspace.clone();
                let sink = sink.clone();
                let scope = scope.clone();
                async move {
                    ctx.provide(Arc::new(RuntimePublicEvents {
                        project: std::sync::Arc::new(project_progress),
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
#[tokio::test]
async fn progress_with_full_origin_is_published_under_the_tool_scope() {
    let (context, seen) = host(false).await;
    let published = publish_progress(&context, &addressed_request(), "call-1", "run-1", &fields());
    assert!(published);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].1, "session.next.tool.progress");
    let origin = &seen[0].0;
    assert_eq!(origin.session.as_deref(), Some("session"));
    assert_eq!(origin.turn.as_deref(), Some("turn-1"));
    assert_eq!(origin.execution.as_deref(), Some("run-1"));
    assert_eq!(origin.agent.as_deref(), Some("runtime-1-i1"));
    assert_eq!(origin.tool.as_deref(), Some("call-1"));
    assert_eq!(seen[0].2["messageID"], "msg-1");
    assert_eq!(seen[0].2["callID"], "call-1");
    assert_eq!(seen[0].2["output"], "new\n");
}

#[tokio::test]
async fn progress_without_a_message_is_not_published() {
    let (context, seen) = host(false).await;
    for missing in ["turn", "agent", "message"] {
        let mut request = addressed_request();
        match missing {
            "turn" => request.turn_id = None,
            "agent" => request.agent_instance_id = None,
            _ => request.tool_message_id = None,
        }
        assert!(
            !publish_progress(&context, &request, "call-1", "run-1", &fields()),
            "{missing} is required to publish"
        );
    }
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn progress_for_an_unbound_session_is_not_published() {
    let (context, seen) = host(false).await;
    let mut request = addressed_request();
    request.session_id = Some("other-session".into());
    assert!(!publish_progress(
        &context,
        &request,
        "call-1",
        "run-1",
        &fields()
    ));
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_failed_write_is_reported_to_the_caller() {
    let (context, _) = host(true).await;
    assert!(!publish_progress(
        &context,
        &addressed_request(),
        "call-1",
        "run-1",
        &fields()
    ));
}
