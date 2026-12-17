//! Attempt records: outbound model requests reported by the model service.

use super::{AttemptFailed, AttemptFinished, AttemptKey};
use crate::inspector::capture::{NetworkStore, store::RequestSeed};
use cac_llm_contracts::{ModelFailureView, ModelReplyView, ModelRequestView};
use core_contracts::{ErrorCategory, ModelRef};
use model_access_contracts::inference::{CallPurpose, ModelUsage, StopReason};

fn model() -> ModelRef {
    ModelRef {
        provider_id: Some("provider-1".to_owned()),
        model_id: "model-1".to_owned(),
    }
}

fn request(body: &str) -> ModelRequestView {
    ModelRequestView {
        method: "POST".to_owned(),
        path: "/v1/chat/completions".to_owned(),
        query: None,
        headers: vec![("content-type".to_owned(), "application/json".to_owned())],
        body: body.as_bytes().to_vec(),
        streaming: true,
    }
}

fn failure() -> ModelFailureView {
    ModelFailureView {
        category: ErrorCategory::PermissionDenied,
        usage: None,
        retry_after: None,
        limit_kind: None,
        retry_advice: None,
        switch_requested: false,
        withheld: None,
        error_code: Some("invalid_api_key".to_owned()),
        upstream_error_code: None,
        recovery_hint: None,
        status_code: Some(401u16),
        headers: Vec::new(),
        raw_error: Some("denied".to_owned()),
    }
}

fn key<'a>(model: &'a ModelRef, request: &'a ModelRequestView) -> AttemptKey<'a> {
    AttemptKey {
        model,
        attempt: 1u32,
        request,
    }
}

fn failed<'a>(
    model: &'a ModelRef,
    request: &'a ModelRequestView,
    session_id: Option<&'a str>,
    failure: &'a ModelFailureView,
) -> AttemptFailed<'a> {
    AttemptFailed {
        model,
        purpose: CallPurpose::Primary,
        attempt: 1u32,
        request,
        session_id,
        failure,
    }
}

/// UT for a failed attempt pairing with its start event.
///
/// # Brief
/// Start one attempt, then report the same attempt as failed with HTTP 401;
/// the store keeps one `failed` attempt carrying the status code and error.
#[test]
fn ut_attempt_failed_pairs_with_started() {
    let store = NetworkStore::with_capacity(4usize);
    let model = model();
    let request = request(r#"{"model":"m"}"#);
    let failure = failure();
    store.attempt_started(key(&model, &request));
    store.attempt_failed(failed(&model, &request, None, &failure));

    let (total, summaries) = store.summaries("", 10usize);
    assert_eq!(total, 1usize);
    assert_eq!(summaries[0].kind, "attempt");
    assert_eq!(summaries[0].state, "failed");
    assert_eq!(summaries[0].status_code, Some(401u16));
    assert_eq!(
        summaries[0].error.as_deref(),
        Some("permission_denied · HTTP 401 · invalid_api_key")
    );
    let detail = store.detail(summaries[0].id).expect("detail exists");
    let body = detail["record"]["responseBody"]
        .as_str()
        .expect("response body");
    assert!(body.contains(r#""rawError": "denied""#));
    assert!(body.contains(r#""statusCode": 401"#));
}

/// UT for a failure that arrives without a start event.
///
/// # Brief
/// Report a failed attempt that was never started; the store still keeps a
/// `failed` record with the request and no start time.
#[test]
fn ut_attempt_failed_without_started_is_still_recorded() {
    let store = NetworkStore::with_capacity(4usize);
    let model = model();
    let request = request(r#"{"model":"m"}"#);
    let failure = failure();
    store.attempt_failed(failed(&model, &request, None, &failure));

    let (total, summaries) = store.summaries("", 10usize);
    assert_eq!(total, 1usize);
    assert_eq!(summaries[0].state, "failed");
    assert_eq!(summaries[0].started_at, None);
    let detail = store.detail(summaries[0].id).expect("detail exists");
    assert!(detail["record"].get("startedAt").is_none());
    assert_eq!(detail["record"]["statusCode"], 401);
    assert!(
        detail["record"]["requestBody"]
            .as_str()
            .is_some_and(|body| body.contains(r#""model":"m""#))
    );
}

/// UT for a successful attempt pairing with its start event.
///
/// # Brief
/// Start one attempt, then report it finished with `EndTurn`; the record is
/// `finished` and the response body carries the stop reason and usage.
#[test]
fn ut_attempt_finished_pairs_with_started() {
    let store = NetworkStore::with_capacity(4usize);
    let model = model();
    let request = request(r#"{"model":"m"}"#);
    let reply = ModelReplyView {
        message_id: Some("message-1".to_owned()),
        content: Vec::new(),
        usage: ModelUsage {
            input_tokens: 12u64,
            output_tokens: 3u64,
            cached_input_tokens: 0u64,
            cost_micros: 0u64,
        },
        finish: StopReason::EndTurn,
    };
    store.attempt_started(key(&model, &request));
    store.attempt_finished(AttemptFinished {
        model: &model,
        purpose: CallPurpose::Primary,
        attempt: 1u32,
        request: &request,
        session_id: None,
        reply: &reply,
    });

    let (_, summaries) = store.summaries("", 10usize);
    assert_eq!(summaries[0].state, "finished");
    assert_eq!(summaries[0].status_code, None);
    let detail = store.detail(summaries[0].id).expect("detail exists");
    let body = detail["record"]["responseBody"]
        .as_str()
        .expect("response body");
    assert!(body.contains(r#""finish": "end_turn""#));
    assert!(body.contains(r#""inputTokens": 12"#));
}

/// UT for the downstream retry decision on a failed attempt.
///
/// # Brief
/// Fail one attempt and apply a downstream decision that asks for a retry;
/// the record stays `failed` and is flagged as replaced by a retry.
#[test]
fn ut_attempt_marks_retry_decision() {
    let store = NetworkStore::with_capacity(4usize);
    let model = model();
    let request = request(r#"{"model":"m"}"#);
    let failure = failure();
    store.attempt_started(key(&model, &request));
    let id = store.attempt_failed(failed(&model, &request, None, &failure));

    store.attempt_decision(id, None, true);

    let detail = store.detail(id).expect("detail exists");
    assert_eq!(detail["record"]["state"], "failed");
    assert_eq!(detail["record"]["retried"], true);
}

/// UT for pairing attempts by request identity.
///
/// # Brief
/// Start two attempts of the same model and attempt number with different
/// bodies, then fail the second; only the second record becomes `failed`.
#[test]
fn ut_attempt_pairs_by_request_identity() {
    let store = NetworkStore::with_capacity(4usize);
    let model = model();
    let first = request(r#"{"model":"first"}"#);
    let second = request(r#"{"model":"second"}"#);
    let failure = failure();
    store.attempt_started(key(&model, &first));
    let second_id = store.attempt_started(key(&model, &second));
    store.attempt_failed(failed(&model, &second, None, &failure));

    let (total, summaries) = store.summaries("", 10usize);
    assert_eq!(total, 2usize);
    let first_id = summaries
        .iter()
        .find(|summary| summary.id != second_id)
        .map(|summary| summary.id)
        .expect("first attempt is listed");
    assert_eq!(
        store.detail(first_id).expect("detail exists")["record"]["state"],
        "sent"
    );
    assert_eq!(
        store.detail(second_id).expect("detail exists")["record"]["state"],
        "failed"
    );
}

/// UT for the hook retry notification.
///
/// # Brief
/// Start one attempt and report that a hook subscriber asked for the retry;
/// the record names the hook as the retry source.
#[test]
fn ut_attempt_marks_hook_retry() {
    let store = NetworkStore::with_capacity(4usize);
    let model = model();
    let request = request(r#"{"model":"m"}"#);
    let id = store.attempt_started(key(&model, &request));

    store.attempt_hook_retry(key(&model, &request));

    let detail = store.detail(id).expect("detail exists");
    assert_eq!(detail["record"]["retrySource"], "hook");
}

/// UT for a failure whose payload carries no session identity.
///
/// # Brief
/// Fail an attempt without a structured call; the record has no session field.
#[test]
fn ut_attempt_omits_missing_session() {
    let store = NetworkStore::with_capacity(4usize);
    let model = model();
    let request = request(r#"{"model":"m"}"#);
    let failure = failure();

    let id = store.attempt_failed(failed(&model, &request, None, &failure));

    let detail = store.detail(id).expect("detail exists");
    assert!(detail["record"].get("sessionId").is_none());
    assert!(detail["record"].get("runId").is_none());
}

/// UT for a failure whose payload carries a session identity.
///
/// # Brief
/// Fail an attempt with `session_id = Some("session-9")`; the record shows it.
#[test]
fn ut_attempt_keeps_reported_session() {
    let store = NetworkStore::with_capacity(4usize);
    let model = model();
    let request = request(r#"{"model":"m"}"#);
    let failure = failure();

    let id = store.attempt_failed(failed(&model, &request, Some("session-9"), &failure));

    assert_eq!(
        store.detail(id).expect("detail exists")["record"]["sessionId"],
        "session-9"
    );
}

/// UT for the cache capacity shared by both record kinds.
///
/// # Brief
/// With capacity 2, add one Agent Runtime record and two attempts; the
/// Agent Runtime record is evicted and two attempts remain.
#[test]
fn ut_capacity_is_shared_across_kinds() {
    let store = NetworkStore::with_capacity(2usize);
    let model = model();
    let request = request(r#"{"model":"m"}"#);
    store.begin_request(RequestSeed {
        session_id: "session-1".to_owned(),
        run_id: "run-1".to_owned(),
        turn_id: "turn-1".to_owned(),
        request_id: "request-1".to_owned(),
        query_source: "user".to_owned(),
        provider_id: Some("provider-1".to_owned()),
        model_id: Some("model-1".to_owned()),
        body: b"{}".to_vec(),
        truncated: false,
    });
    store.attempt_started(key(&model, &request));
    store.attempt_started(key(&model, &request));

    let (total, summaries) = store.summaries("", 10usize);
    assert_eq!(total, 2usize);
    assert!(summaries.iter().all(|summary| summary.kind == "attempt"));
    assert!(store.records().is_empty());
}

/// UT for clearing both record kinds.
///
/// # Brief
/// Add one Agent Runtime record and one attempt, then clear; nothing remains.
#[test]
fn ut_clear_drops_attempts_too() {
    let store = NetworkStore::with_capacity(4usize);
    let model = model();
    let request = request(r#"{"model":"m"}"#);
    store.attempt_started(key(&model, &request));

    store.clear();

    assert_eq!(store.summaries("", 10usize).0, 0usize);
    assert!(store.attempts().is_empty());
}
