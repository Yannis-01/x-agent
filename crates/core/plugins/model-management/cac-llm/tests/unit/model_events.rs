use super::*;
use cac_llm_contracts::request_log::{
    RetryDecision, observe_attempt, recording_observer, with_attempt_observer,
};
use cordis_plugin_sdk::{InjectSpec, Listener, ListenerOptions, Runtime};
use core_contracts::{
    ModelUsage,
    structured_model::{ContentBlock, ModelReply, StopReason},
};
use futures_util::stream;
use model_selection_contracts::events::SessionModelChanged;
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

#[tokio::test]
async fn retry_and_final_result_share_one_logical_call_id() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let published = Arc::new(Mutex::new(None));
    let seen_retries = Arc::new(Mutex::new(Vec::new()));
    let seen_results = Arc::new(Mutex::new(Vec::new()));
    let _publisher = context
        .inject("test.model-result-events", InjectSpec::none(), {
            let (published, retries, results) = (
                published.clone(),
                seen_retries.clone(),
                seen_results.clone(),
            );
            move |plugin: PluginRunContext| {
                *published.lock().unwrap() = Some(plugin.clone());
                let retries = retries.clone();
                plugin
                    .on(
                        Listener::<SessionRetryScheduledEvent>::sync(move |_, event| {
                            retries.lock().unwrap().push(event.properties.clone());
                            Ok(())
                        })
                        .options(ListenerOptions::global()),
                    )
                    .unwrap();
                let results = results.clone();
                plugin
                    .on(
                        Listener::<SessionModelResultReadyEvent>::sync(move |_, event| {
                            assert_eq!(event.session_id.as_deref(), Some("session"));
                            assert_eq!(event.visibility, SessionModelResultReadyEvent::VISIBILITY);
                            results.lock().unwrap().push(event.properties.clone());
                            Ok(())
                        })
                        .options(ListenerOptions::global()),
                    )
                    .unwrap();
                async { Ok::<_, std::io::Error>(()) }
            }
        })
        .await
        .unwrap();

    let mut call = CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now(),
        "subject".into(),
    );
    call.session_id = Some(SessionId::from("session"));
    let publisher = published.lock().unwrap().take().unwrap();
    let events = SessionModelEvents::for_call(
        ModelNotifications::new(publisher).unwrap(),
        &call,
        ModelRef {
            provider_id: None,
            model_id: "model".into(),
        },
    )
    .unwrap();
    let mock: ChunkStream = Box::pin(stream::once(async {
        observe_attempt(AttemptEvent::Start);
        observe_attempt(AttemptEvent::RetryScheduled(RetryDecision {
            retry_number: 1,
            max_retries: 2,
            delay: Duration::from_millis(10),
            error_category: ErrorCategory::RateLimited,
        }));
        observe_attempt(AttemptEvent::Start);
        Chunk::Finish(Ok(ModelReply {
            message_id: Some("message".into()),
            content: vec![ContentBlock::Text {
                text: "answer".into(),
                citations: None,
                cache_control: None,
            }],
            usage: ModelUsage::default(),
            finish: StopReason::EndTurn,
        }))
    }));
    let chunks: Vec<_> = events
        .clone()
        .observe_result(events.observe_retries(mock))
        .collect()
        .await;
    assert!(matches!(chunks.as_slice(), [Chunk::Finish(Ok(_))]));
    let retries = seen_retries.lock().unwrap();
    let results = seen_results.lock().unwrap();
    assert_eq!(retries.len(), 1);
    assert_eq!(results.len(), 1);
    assert_eq!(retries[0].model_request_id, results[0].model_request_id);
    assert!(
        matches!(&results[0].result, ModelCallResult::Succeeded { message_id, content, .. }
        if message_id.as_deref() == Some("message") && content.len() == 1)
    );
}

#[tokio::test]
async fn scoped_events_deduplicate_and_only_commit_a_terminal_model_failure() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = runtime.context();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (send, mut publisher) = tokio::sync::mpsc::unbounded_channel();
    let _plugin = host
        .inject(
            "test.model-notices",
            InjectSpec::none(),
            move |ctx: PluginRunContext| {
                macro_rules! record {
                    ($event:ty, $name:literal, $check:expr) => {{
                        let tx = tx.clone();
                        ctx.on(Listener::<$event>::sync(move |_, event| {
                            ($check)(&event.properties);
                            tx.send($name).unwrap();
                            Ok(())
                        })
                        .options(ListenerOptions::global()))
                            .unwrap();
                    }};
                }
                record!(SessionModelPermissionLostEvent, "lost", |_| ());
                record!(SessionModelPermissionRestoredEvent, "restored", |_| ());
                record!(CatalogEmptyEvent, "empty", |_| ());
                record!(
                    QueueStatusChangedEvent,
                    "queue",
                    |p: &QueueStatusChanged| assert_eq!(p.queue_count, 3)
                );
                record!(
                    ThinkingChangedEvent,
                    "thinking",
                    |p: &ThinkingChanged| assert!(p.thinking_enabled)
                );
                record!(
                    StreamingFallbackEvent,
                    "fallback",
                    |p: &StreamingFallback| assert_eq!(p.attempt_id, 2)
                );
                record!(
                    SessionModelRequestFailedEvent,
                    "failed",
                    |p: &SessionModelRequestFailed| {
                        assert_eq!(p.attempt_count, 2);
                        assert!(!p.error_message.contains("private"));
                    }
                );
                send.send(ctx).unwrap();
                async { Ok::<_, std::io::Error>(()) }
            },
        )
        .await
        .unwrap();
    let publisher = publisher.recv().await.unwrap();
    let notices = ModelNotifications::new(publisher.clone()).unwrap();
    let session = SessionId::from("s");
    let model = ModelRef {
        provider_id: Some("a".into()),
        model_id: "selected".into(),
    };
    let other = ModelRef {
        provider_id: Some("b".into()),
        ..model.clone()
    };
    for _ in 0..2 {
        notices.empty(&session);
        notices.lost(&session, &model, PermissionLossReason::PermissionLost);
    }
    notices.available(&session, &other, true);
    notices.available(&session, &model, false);
    assert_eq!(rx.try_recv().unwrap(), "empty");
    assert_eq!(rx.try_recv().unwrap(), "lost");
    assert!(rx.try_recv().is_err());
    notices.available(&session, &model, true);
    notices.available(&session, &model, true);
    notices.empty(&session);
    assert_eq!(rx.try_recv().unwrap(), "restored");
    assert_eq!(rx.try_recv().unwrap(), "empty");
    notices.lost(&session, &model, PermissionLossReason::ModelNotInCatalog);
    let event = envelope::<SessionModelChangedEvent, _>(
        "model-selection",
        SessionModelChanged {
            model_id: other.model_id.clone(),
            provider_id: other.provider_id.clone(),
        },
    );
    publisher
        .emit::<SessionModelChangedEvent>(event.with_session_id(session.to_string()))
        .unwrap();
    notices.available(&session, &model, true);
    assert_eq!(rx.try_recv().unwrap(), "lost");
    assert!(rx.try_recv().is_err());

    thinking_saved(&publisher, &session, false, false);
    thinking_saved(&publisher, &session, false, true);
    assert_eq!(rx.try_recv().unwrap(), "thinking");
    let mut call = CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now(),
        "subject".into(),
    );
    call.session_id = Some(session);
    // A retry decision can be followed by cancellation before any new attempt.
    let interrupted = SessionModelEvents::for_call(notices.clone(), &call, model.clone()).unwrap();
    let stream = interrupted.observe_retries(Box::pin(stream::once(async {
        observe_attempt(AttemptEvent::Start);
        observe_attempt(AttemptEvent::RetryScheduled(RetryDecision {
            retry_number: 1,
            max_retries: 1,
            delay: Duration::from_millis(200),
            error_category: ErrorCategory::RateLimited,
        }));
        Chunk::Finish(Err(ErrorCategory::Cancelled.into()))
    })));
    interrupted
        .clone()
        .observe_result(stream)
        .collect::<Vec<_>>()
        .await;
    assert_eq!(interrupted.attempt.load(Ordering::Relaxed), 1);
    assert!(rx.try_recv().is_err());

    use agent_runtime_contracts::{
        execution_and_scheduling::{
            AgentIdentity, AgentState, AgentStatus, InputOrigin, LoopError, LoopErrorReason,
            LoopStatus, RunId, VisibilityStatus,
        },
        services::execution_and_scheduling::events::{
            AgentCompleted, LoopLlmRequestPreOutput, LoopLlmRequestView,
        },
    };
    for (outcome, abort_requested, phase, last_turn, terminal) in [
        (
            LoopOutcome::Completed,
            false,
            ErrorPhase::ModelRequest,
            "turn",
            false,
        ),
        (
            LoopOutcome::Failed,
            true,
            ErrorPhase::ModelRequest,
            "turn",
            false,
        ),
        (
            LoopOutcome::Failed,
            false,
            ErrorPhase::ToolExecution,
            "turn",
            false,
        ),
        (
            LoopOutcome::Failed,
            false,
            ErrorPhase::ModelRequest,
            "another",
            false,
        ),
        (
            LoopOutcome::Failed,
            false,
            ErrorPhase::ModelRequest,
            "turn",
            true,
        ),
    ] {
        let session_id = call.session_id.clone().unwrap();
        let run_id = RunId::new("run-independent-of-trace");
        let input = LoopLlmRequestPreArgs {
            session_id: session_id.clone(),
            run_id: run_id.clone(),
            turn_id: core_contracts::TurnId::from("turn"),
            request: LoopLlmRequestView {
                request_id: call.request_id.clone(),
                model: Some(model.clone()),
                query_source: "main".into(),
                messages: vec![],
                system_prompt: vec![],
                tools: vec![],
                options: Default::default(),
            },
        };
        let output = publisher
            .waterfall::<LoopLlmRequestPreWaterfall, _, _>(input, |args| async move {
                Ok(LoopLlmRequestPreOutput {
                    request: Some(args.request),
                    ..Default::default()
                })
            })
            .await
            .unwrap();
        assert_eq!(output.request.unwrap().request_id, call.request_id);
        let events = SessionModelEvents::for_call(notices.clone(), &call, model.clone()).unwrap();
        let source: ChunkStream = Box::pin(async_stream::stream! {
            for _ in 0..2 {
                yield Chunk::Extension { block_index: None, kind: "queue.status_changed".into(),
                    payload: serde_json::json!({"queueCount":3,"estimatedWaitSeconds":20}) };
            }
            observe_attempt(AttemptEvent::Start);
        observe_attempt(AttemptEvent::RetryScheduled(RetryDecision {retry_number:1, max_retries:1, delay: Duration::ZERO, error_category: ErrorCategory::RateLimited}));
            observe_attempt(AttemptEvent::Start);
            report_streaming_fallback();
            report_streaming_fallback();
            let mut error = model_access_contracts::inference::CallFailure::from(ErrorCategory::Unavailable);
            error.raw_error = Some("private".into());
            yield Chunk::Finish(Err(error));
        });
        let source = events.observe_retries(source);
        events.observe_result(source).collect::<Vec<_>>().await;
        assert_eq!(rx.try_recv().unwrap(), "queue");
        assert_eq!(rx.try_recv().unwrap(), "fallback");
        assert!(rx.try_recv().is_err());
        let end = AgentCompleted {
            identity: AgentIdentity {
                session_id: session_id.clone(),
                ..Default::default()
            },
            run_id,
            outcome,
            abort_requested,
            stop_reason: None,
            instance_error: None,
            errors: vec![LoopError {
                turn_id: Some(core_contracts::TurnId::from(last_turn)),
                phase,
                reason: LoopErrorReason::HandlerFailed,
                message: "upstream".into(),
                retryable: false,
            }],
            agent_state: AgentState {
                status: VisibilityStatus::Idle,
                loop_status: LoopStatus::default(),
                agent_status: AgentStatus::Idle,
            },
            usage: Default::default(),
            input_origin: InputOrigin::User,
        };
        for _ in 0..2 {
            publisher
                .emit::<AgentCompletedEvent>(
                    envelope::<AgentCompletedEvent, _>("agent-runtime", end.clone())
                        .with_session_id(session_id.to_string()),
                )
                .unwrap();
        }
        assert!(notices.requests.lock().unwrap().is_empty());
        if terminal {
            assert_eq!(rx.try_recv().unwrap(), "failed");
        }
        assert!(rx.try_recv().is_err());
    }
}

#[tokio::test]
async fn recording_forwards_attempt_boundaries_without_forwarding_error_bodies() {
    let notifications = Arc::new(Mutex::new(Vec::new()));
    let captured = notifications.clone();
    let logged = Arc::new(AtomicU32::new(0));
    let recorded = logged.clone();
    with_attempt_observer(
        Arc::new(move |event| {
            captured.lock().unwrap().push(match event {
                AttemptEvent::Start => "start",
                AttemptEvent::RetryScheduled(_) => "retry",
                _ => panic!("private transport details escaped"),
            });
        }),
        async {
            let logger = recording_observer(Arc::new(move |_| {
                recorded.fetch_add(1, Ordering::Relaxed);
            }));
            with_attempt_observer(logger, async {
                observe_attempt(AttemptEvent::Start);
                observe_attempt(AttemptEvent::HttpError(503, Some(b"private")));
                observe_attempt(AttemptEvent::RetryScheduled(RetryDecision {
                    retry_number: 1,
                    max_retries: 1,
                    delay: Duration::ZERO,
                    error_category: ErrorCategory::Unavailable,
                }));
                observe_attempt(AttemptEvent::Start);
            })
            .await;
        },
    )
    .await;
    assert_eq!(*notifications.lock().unwrap(), ["start", "retry", "start"]);
    assert_eq!(logged.load(Ordering::Relaxed), 4);
}
