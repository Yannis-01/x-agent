use agent_contracts::*;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

#[test]
fn identifiers_are_typed_and_displayable() {
    let session = SessionId::from("session-1");
    assert_eq!(session.as_str(), "session-1");
    assert_eq!(session.to_string(), "session-1");
    let cloned = session.clone();
    assert_eq!(session, cloned);
}

#[test]
fn turn_state_terminal_and_recoverability_rules_are_explicit() {
    assert!(TurnState::Completed.is_terminal());
    assert!(TurnState::Failed.is_terminal());
    assert!(TurnState::Cancelled.is_terminal());
    assert!(!TurnState::Running.is_terminal());
    assert!(TurnState::Suspended.can_recover());
    assert!(TurnState::Reconcile.can_recover());
    assert!(TurnState::Failed.can_recover());
    assert!(!TurnState::Cancelled.can_recover());
    assert!(!TurnState::Completed.can_recover());
}

#[test]
fn error_object_keeps_retry_metadata_and_details() {
    let mut details = BTreeMap::new();
    details.insert("expected_version".to_owned(), "7".to_owned());
    let error = ErrorObject::new(
        ErrorCategory::Conflict,
        409,
        "conflict",
        "resource version conflict",
        RequestId::from("req-1"),
    )
    .retry_after(Duration::from_secs(2))
    .with_details(details);

    assert_eq!(error.code, "conflict");
    assert!(error.retryable);
    assert_eq!(error.retry_after, Some(Duration::from_secs(2)));
    assert_eq!(error.details["expected_version"], "7");
}

#[test]
fn durable_event_uses_session_sequence_and_transient_event_uses_stream_sequence() {
    let durable = EventEnvelope::durable(
        EventId::from("evt-1"),
        SessionId::from("session-1"),
        "turn.completed",
        1,
        10,
        Cursor::from("session-1:10"),
        "{}".to_owned(),
    );
    assert_eq!(durable.sequence, Some(10));
    assert_eq!(durable.stream_sequence, None);
    assert_eq!(durable.durability, Durability::Durable);

    let transient = EventEnvelope::transient(
        EventId::from("evt-2"),
        SessionId::from("session-1"),
        "turn.progress",
        1,
        11,
        "{}".to_owned(),
    );
    assert_eq!(transient.sequence, None);
    assert_eq!(transient.stream_sequence, Some(11));
    assert_eq!(transient.durability, Durability::Transient);
}

#[test]
fn event_cursor_round_trips_session_and_sequence() {
    let cursor = EventCursor::new(SessionId::from("session-1"), 100).unwrap();
    assert_eq!(cursor.session_id().as_str(), "session-1");
    assert_eq!(cursor.sequence(), 100);

    let wire_cursor = cursor.to_cursor();
    assert_eq!(wire_cursor.as_str(), "session-1:100");
    assert_eq!(EventCursor::parse(wire_cursor.as_str()).unwrap(), cursor);
}

#[test]
fn event_cursor_rejects_malformed_or_negative_positions() {
    assert_eq!(
        EventCursor::parse("").unwrap_err(),
        EventCursorError::MissingSessionId
    );
    assert_eq!(
        EventCursor::parse("session-1:not-a-number").unwrap_err(),
        EventCursorError::InvalidSequence
    );
    assert_eq!(
        EventCursor::new(SessionId::from("session-1"), -1).unwrap_err(),
        EventCursorError::InvalidSequence
    );
}

#[test]
fn event_page_request_applies_default_and_maximum_limits() {
    let first_page = EventPageRequest::first(SessionId::from("session-1"));
    assert_eq!(first_page.limit(), DEFAULT_EVENT_PAGE_SIZE);
    assert!(first_page.cursor().is_none());

    let cursor = EventCursor::new(SessionId::from("session-1"), 10)
        .unwrap()
        .to_cursor();
    let request = EventPageRequest::new(SessionId::from("session-1"), Some(cursor), 25).unwrap();
    assert_eq!(request.limit(), 25);

    assert_eq!(
        EventPageRequest::new(SessionId::from("session-1"), None, 0).unwrap_err(),
        EventPageError::InvalidLimit
    );
    assert_eq!(
        EventPageRequest::new(SessionId::from("session-1"), None, MAX_EVENT_PAGE_SIZE + 1,)
            .unwrap_err(),
        EventPageError::InvalidLimit
    );
}

#[test]
fn event_batch_requires_durable_events_from_one_session_in_sequence() {
    let first = EventEnvelope::durable(
        EventId::from("evt-1"),
        SessionId::from("session-1"),
        "turn.started",
        1,
        1,
        Cursor::from("session-1:1"),
        "{}".to_owned(),
    );
    let second = EventEnvelope::durable(
        EventId::from("evt-2"),
        SessionId::from("session-1"),
        "turn.completed",
        1,
        2,
        Cursor::from("session-1:2"),
        "{}".to_owned(),
    );
    let batch = EventBatch::new(
        SessionId::from("session-1"),
        vec![first.clone(), second],
        Some(Cursor::from("session-1:2")),
        false,
    )
    .unwrap();
    assert_eq!(batch.events.len(), 2);
    assert_eq!(batch.next_cursor.as_ref().unwrap().as_str(), "session-1:2");
    assert!(!batch.has_more);

    let transient = EventEnvelope::transient(
        EventId::from("evt-live"),
        SessionId::from("session-1"),
        "turn.progress",
        1,
        3,
        "{}".to_owned(),
    );
    assert_eq!(
        EventBatch::new(SessionId::from("session-1"), vec![transient], None, false,).unwrap_err(),
        EventBatchError::TransientEvent
    );

    assert_eq!(
        EventBatch::new(
            SessionId::from("session-1"),
            vec![first],
            Some(Cursor::from("other-session:1")),
            false,
        )
        .unwrap_err(),
        EventBatchError::CursorSessionMismatch
    );
}

#[test]
fn call_context_carries_deadline_and_cancellation() {
    let deadline = Instant::now() + Duration::from_secs(10);
    let context = CallContext::new(
        RequestId::from("req-1"),
        TraceId::from("trace-1"),
        deadline,
        SubjectId::from("user-1"),
    );
    assert_eq!(context.request_id.as_str(), "req-1");
    assert!(!context.is_cancelled());
    context.cancellation_token.cancel();
    assert!(context.is_cancelled());
    assert!(context.deadline > Instant::now());
}

#[test]
fn first_token_observation_preserves_the_original_sink_and_cancellation() {
    use std::sync::{Arc, Mutex};

    let mut context = CallContext::new(
        "req".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(10),
        "owner".into(),
    );
    let observations = Arc::new(Mutex::new(Vec::new()));
    let original = observations.clone();
    context.set_transient_sink(move |update| {
        original.lock().unwrap().push(match update {
            TransientUpdate::Token(_) => "token",
            TransientUpdate::ToolProgress { .. } => "tool",
        });
    });
    let first = observations.clone();
    context.observe_first_token(move || first.lock().unwrap().push("first"));
    let cloned = context.clone();
    context.emit_token("");
    context.emit_tool_progress("uppercase", ToolProgressPhase::Started);
    context.emit_token("one");
    cloned.emit_token("two");
    context.cancellation_token.cancel();
    cloned.emit_token("ignored");
    assert_eq!(
        *observations.lock().unwrap(),
        ["tool", "first", "token", "token"]
    );
}

#[test]
fn submit_turn_requires_session_and_idempotency() {
    let input = SubmitTurn::new(
        RequestId::from("req-1"),
        IdempotencyKey::from("idem-1"),
        SessionId::from("session-1"),
        "hello".to_owned(),
    );
    assert!(input.validate().is_ok());

    let invalid = SubmitTurn::new(
        RequestId::from("req-1"),
        IdempotencyKey::from(""),
        SessionId::from("session-1"),
        "hello".to_owned(),
    );
    assert_eq!(
        invalid.validate(),
        Err(ValidationError::MissingIdempotencyKey)
    );
}

#[test]
fn all_write_dtos_validate_required_identity_fields() {
    let create = CreateSession {
        request_id: RequestId::from("req-1"),
        idempotency_key: IdempotencyKey::from("idem-1"),
        workspace_id: WorkspaceId::from("workspace-1"),
        title: "Demo".to_owned(),
        config_profile: "default".to_owned(),
    };
    assert!(create.validate().is_ok());

    let cancel = CancelTurn {
        request_id: RequestId::from("req-1"),
        idempotency_key: IdempotencyKey::from("idem-1"),
        turn_id: TurnId::from("turn-1"),
        reason: "user requested".to_owned(),
        state_version: 3,
    };
    assert!(cancel.validate().is_ok());

    let approval = ApprovalDecision {
        request_id: RequestId::from("req-1"),
        idempotency_key: IdempotencyKey::from("idem-1"),
        approval_id: ApprovalId::from("approval-1"),
        decision: ApprovalDecisionKind::Approved,
        turn_state_version: 3,
    };
    assert!(approval.validate().is_ok());

    let resume = ResumeTurn {
        request_id: RequestId::from("req-1"),
        idempotency_key: IdempotencyKey::from("idem-1"),
        turn_id: TurnId::from("turn-1"),
        state_version: 3,
    };
    assert!(resume.validate().is_ok());

    let invalid = CancelTurn {
        state_version: -1,
        ..cancel
    };
    assert_eq!(
        invalid.validate(),
        Err(ValidationError::InvalidStateVersion)
    );
}

#[test]
fn error_categories_have_designated_status_and_retry_policy() {
    assert_eq!(ErrorCategory::Conflict.default_status(), 409);
    assert_eq!(ErrorCategory::QueueFull.default_status(), 429);
    assert_eq!(ErrorCategory::Internal.default_status(), 500);

    assert!(
        ErrorObject::new(
            ErrorCategory::Conflict,
            409,
            "conflict",
            "stale",
            RequestId::from("req-1"),
        )
        .retryable
    );
    assert!(
        !ErrorObject::new(
            ErrorCategory::PermissionDenied,
            403,
            "permission_denied",
            "denied",
            RequestId::from("req-1"),
        )
        .retryable
    );
}

#[test]
fn model_bearer_debug_is_redacted() {
    let bearer = agent_contracts::ModelBearer::new("Bearer test-secret".into());
    assert_eq!(bearer.expose(), "Bearer test-secret");
    assert_eq!(format!("{bearer:?}"), "ModelBearer([REDACTED])");
    assert!(!format!("{:?}", Some(bearer)).contains("test-secret"));
}
