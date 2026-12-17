//! Outbound model request attempts reported by the model service.
//!
//! The model service publishes `model-request/started`, `model-request/retried`,
//! `model-request/failed` and `post/model-request` for its outbound attempts.
//! Each attempt becomes one record. These events carry no run or turn identity,
//! so attempts are never joined to the Agent Runtime records, and a field that
//! an event does not carry is left out of the record.

use super::store::{NetworkStore, lossy, now_ms, truncate};
use super::view::{self, SummaryView};
use cac_llm_contracts::{ModelFailureView, ModelReplyView, ModelRequestView};
use core_contracts::ModelRef;
use model_access_contracts::inference::{
    CallPurpose, LimitKind, ModelUsage, StopReason, TerminalRecoveryHint,
};
use serde_json::{Map, Value, json};
use std::{
    collections::{VecDeque, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    time::Instant,
};

const OPEN: &str = "sent";
const SOURCE: &str = "model-service/model-request";

/// Identity shared by the start and terminal events of one attempt.
pub(crate) struct AttemptKey<'a> {
    pub(crate) model: &'a ModelRef,
    pub(crate) attempt: u32,
    pub(crate) request: &'a ModelRequestView,
}

/// Payload of `model-request/failed`.
pub(crate) struct AttemptFailed<'a> {
    pub(crate) model: &'a ModelRef,
    pub(crate) purpose: CallPurpose,
    pub(crate) attempt: u32,
    pub(crate) request: &'a ModelRequestView,
    pub(crate) session_id: Option<&'a str>,
    pub(crate) failure: &'a ModelFailureView,
}

/// Payload of `post/model-request`.
pub(crate) struct AttemptFinished<'a> {
    pub(crate) model: &'a ModelRef,
    pub(crate) purpose: CallPurpose,
    pub(crate) attempt: u32,
    pub(crate) request: &'a ModelRequestView,
    pub(crate) session_id: Option<&'a str>,
    pub(crate) reply: &'a ModelReplyView,
}

/// One outbound attempt as the model service reported it.
pub(crate) struct Attempt {
    pub(crate) id: u64,
    pub(crate) provider_id: Option<String>,
    pub(crate) model_id: String,
    pub(crate) attempt: u32,
    pub(crate) fingerprint: u64,
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) query: Option<String>,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
    pub(crate) body_truncated: bool,
    pub(crate) session_id: Option<String>,
    pub(crate) purpose: Option<String>,
    pub(crate) retry_source: Option<&'static str>,
    pub(crate) status_code: Option<u16>,
    pub(crate) failure: Option<Value>,
    pub(crate) reply: Option<Value>,
    pub(crate) retried: bool,
    pub(crate) started_at_ms: Option<u128>,
    pub(crate) started: Option<Instant>,
    pub(crate) completed_at_ms: Option<u128>,
    pub(crate) duration_ms: Option<u128>,
    pub(crate) events: Vec<Value>,
    pub(crate) revision: u64,
    pub(crate) state: &'static str,
}

impl NetworkStore {
    /// Record an outbound attempt and return its id.
    pub(crate) fn attempt_started(&self, key: AttemptKey<'_>) -> u64 {
        let mut attempt = open_attempt(self.next_id(), &key);
        attempt.started_at_ms = Some(now_ms());
        attempt.started = Some(Instant::now());
        let text = format!("{} {}", attempt.method, url(&attempt));
        attempt
            .events
            .push(attempt_event(&attempt, "started", text));
        let id = attempt.id;
        self.attempts().push_front(attempt);
        self.evict();
        id
    }

    /// Note that a hook subscriber asked for a matching open attempt to retry.
    pub(crate) fn attempt_hook_retry(&self, key: AttemptKey<'_>) {
        let mut attempts = self.attempts();
        let Some(attempt) = open_attempt_mut(&mut attempts, &key) else {
            return;
        };
        attempt.retry_source = Some("hook");
        let event = attempt_event(attempt, "retried", "hook subscriber requested this retry");
        attempt.events.push(event);
        attempt.revision += 1;
    }

    /// Record a failed attempt, with or without a preceding start, and return its id.
    pub(crate) fn attempt_failed(&self, failed: AttemptFailed<'_>) -> u64 {
        let key = AttemptKey {
            model: failed.model,
            attempt: failed.attempt,
            request: failed.request,
        };
        let mut attempts = self.attempts();
        let id = self.claimed_id(&mut attempts, &key);
        let Some(attempt) = attempts.iter_mut().find(|attempt| attempt.id == id) else {
            return id;
        };
        close(
            attempt,
            "failed",
            failed.session_id,
            purpose_name(failed.purpose),
        );
        attempt.status_code = failed.failure.status_code;
        attempt.failure = Some(failure_json(failed.failure));
        let text = error_text(attempt.failure.as_ref()).unwrap_or_default();
        let event = attempt_event(attempt, "failed", text);
        attempt.events.push(event);
        attempt.revision += 1;
        drop(attempts);
        self.evict();
        id
    }

    /// Record a successful attempt and return its id.
    pub(crate) fn attempt_finished(&self, finished: AttemptFinished<'_>) -> u64 {
        let key = AttemptKey {
            model: finished.model,
            attempt: finished.attempt,
            request: finished.request,
        };
        let mut attempts = self.attempts();
        let id = self.claimed_id(&mut attempts, &key);
        let Some(attempt) = attempts.iter_mut().find(|attempt| attempt.id == id) else {
            return id;
        };
        close(
            attempt,
            "finished",
            finished.session_id,
            purpose_name(finished.purpose),
        );
        attempt.reply = Some(reply_json(finished.reply));
        let event = attempt_event(attempt, "finished", finish_name(&finished.reply.finish));
        attempt.events.push(event);
        attempt.revision += 1;
        drop(attempts);
        self.evict();
        id
    }

    /// Apply the downstream waterfall decision to an attempt.
    pub(crate) fn attempt_decision(
        &self,
        id: u64,
        failure: Option<&ModelFailureView>,
        retried: bool,
    ) {
        let mut attempts = self.attempts();
        let Some(attempt) = attempts.iter_mut().find(|attempt| attempt.id == id) else {
            return;
        };
        if let Some(failure) = failure {
            attempt.status_code = failure.status_code;
            attempt.failure = Some(failure_json(failure));
        }
        if retried && !attempt.retried {
            attempt.retried = true;
            let event = attempt_event(
                attempt,
                "decision",
                "downstream subscriber requested a retry",
            );
            attempt.events.push(event);
        }
        attempt.revision += 1;
    }

    /// Resolve the open attempt a terminal event belongs to, creating one when the start is missing.
    fn claimed_id(&self, attempts: &mut VecDeque<Attempt>, key: &AttemptKey<'_>) -> u64 {
        if let Some(id) = open_attempt_id(attempts, key) {
            return id;
        }
        let attempt = open_attempt(self.next_id(), key);
        let id = attempt.id;
        attempts.push_front(attempt);
        id
    }
}

/// Build the open state of an attempt from its identity.
fn open_attempt(id: u64, key: &AttemptKey<'_>) -> Attempt {
    let (body, body_truncated) = truncate(key.request.body.clone());
    Attempt {
        id,
        provider_id: key.model.provider_id.clone(),
        model_id: key.model.model_id.clone(),
        attempt: key.attempt,
        fingerprint: fingerprint(key.request),
        method: key.request.method.clone(),
        path: key.request.path.clone(),
        query: key.request.query.clone(),
        headers: key.request.headers.clone(),
        body,
        body_truncated,
        session_id: None,
        purpose: None,
        retry_source: None,
        status_code: None,
        failure: None,
        reply: None,
        retried: false,
        started_at_ms: None,
        started: None,
        completed_at_ms: None,
        duration_ms: None,
        events: Vec::new(),
        revision: 1,
        state: OPEN,
    }
}

/// Find the oldest open attempt that matches the identity of an event.
fn open_attempt_id(attempts: &VecDeque<Attempt>, key: &AttemptKey<'_>) -> Option<u64> {
    open_attempt_index(attempts, key).map(|index| attempts[index].id)
}

/// Find the oldest open attempt that matches the identity of an event.
fn open_attempt_mut<'a>(
    attempts: &'a mut VecDeque<Attempt>,
    key: &AttemptKey<'_>,
) -> Option<&'a mut Attempt> {
    let index = open_attempt_index(attempts, key)?;
    attempts.get_mut(index)
}

fn open_attempt_index(attempts: &VecDeque<Attempt>, key: &AttemptKey<'_>) -> Option<usize> {
    let fingerprint = fingerprint(key.request);
    attempts.iter().rposition(|attempt| {
        attempt.state == OPEN
            && attempt.attempt == key.attempt
            && attempt.provider_id == key.model.provider_id
            && attempt.model_id == key.model.model_id
            && attempt.fingerprint == fingerprint
    })
}

/// Close an attempt and take the identity the terminal event carried.
fn close(attempt: &mut Attempt, state: &'static str, session_id: Option<&str>, purpose: String) {
    attempt.state = state;
    attempt.completed_at_ms = Some(now_ms());
    attempt.duration_ms = attempt.started.map(|started| started.elapsed().as_millis());
    if let Some(session_id) = session_id {
        attempt.session_id = Some(session_id.to_owned());
    }
    attempt.purpose = Some(purpose);
}

fn attempt_event(attempt: &Attempt, kind: &str, text: impl Into<String>) -> Value {
    json!({
        "kind": kind,
        "index": attempt.events.len(),
        "atMs": now_ms(),
        "field": attempt.attempt.to_string(),
        "text": text.into(),
    })
}

/// Hash the wire identity of a request so its start and terminal events pair up.
fn fingerprint(request: &ModelRequestView) -> u64 {
    let mut hasher = DefaultHasher::new();
    request.method.hash(&mut hasher);
    request.path.hash(&mut hasher);
    request.query.hash(&mut hasher);
    for (name, value) in &request.headers {
        name.hash(&mut hasher);
        value.hash(&mut hasher);
    }
    request.body.hash(&mut hasher);
    request.streaming.hash(&mut hasher);
    hasher.finish()
}

/// Build a JSON object, leaving out the fields the event did not carry.
fn object(fields: Vec<(&str, Option<Value>)>) -> Value {
    let mut map = Map::new();
    for (key, value) in fields {
        if let Some(value) = value {
            map.insert(key.to_owned(), value);
        }
    }
    Value::Object(map)
}

fn text(value: Option<String>) -> Option<Value> {
    value.map(Value::String)
}

/// Render a failure as the response body of a failed attempt.
fn failure_json(failure: &ModelFailureView) -> Value {
    object(vec![
        ("category", Some(json!(failure.category.code()))),
        (
            "statusCode",
            failure.status_code.map(|status| json!(status)),
        ),
        ("errorCode", text(failure.error_code.clone())),
        (
            "upstreamErrorCode",
            text(failure.upstream_error_code.clone()),
        ),
        ("rawError", text(failure.raw_error.clone())),
        (
            "headers",
            (!failure.headers.is_empty()).then(|| json!(failure.headers)),
        ),
        (
            "limitKind",
            failure.limit_kind.map(|kind| json!(limit_name(kind))),
        ),
        ("retryAfter", failure.retry_after.map(|_| json!(true))),
        (
            "retryAdvice",
            failure.retry_advice.map(|advice| json!(advice)),
        ),
        ("switchRequested", Some(json!(failure.switch_requested))),
        ("withheld", text(failure.withheld.clone())),
        (
            "recoveryHint",
            failure.recovery_hint.map(|hint| json!(recovery_name(hint))),
        ),
        ("usage", failure.usage.map(usage_json)),
    ])
}

/// Render a successful reply as the response body of a finished attempt.
fn reply_json(reply: &ModelReplyView) -> Value {
    object(vec![
        ("messageId", text(reply.message_id.clone())),
        ("finish", Some(json!(finish_name(&reply.finish)))),
        ("usage", Some(usage_json(reply.usage))),
        ("contentBlocks", Some(json!(reply.content.len()))),
    ])
}

fn usage_json(usage: ModelUsage) -> Value {
    json!({
        "inputTokens": usage.input_tokens,
        "outputTokens": usage.output_tokens,
        "cachedInputTokens": usage.cached_input_tokens,
        "costMicros": usage.cost_micros,
    })
}

/// One line naming a failure: its category, HTTP status and error code.
fn error_text(failure: Option<&Value>) -> Option<String> {
    let failure = failure?;
    let mut parts = Vec::new();
    if let Some(category) = failure["category"].as_str() {
        parts.push(category.to_owned());
    }
    if let Some(status) = failure["statusCode"].as_u64() {
        parts.push(format!("HTTP {status}"));
    }
    if let Some(code) = failure["errorCode"].as_str() {
        parts.push(code.to_owned());
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// Request path with its query string, when the event carried one.
fn url(attempt: &Attempt) -> String {
    match &attempt.query {
        Some(query) => format!("{}?{query}", attempt.path),
        None => attempt.path.clone(),
    }
}

fn response_bytes(attempt: &Attempt) -> usize {
    attempt
        .failure
        .as_ref()
        .or(attempt.reply.as_ref())
        .map_or(0, |value| value.to_string().len())
}

/// Purpose as a stable lowercase name; unknown variants keep their Debug form.
fn purpose_name(purpose: CallPurpose) -> String {
    match purpose {
        CallPurpose::Auxiliary => "auxiliary",
        CallPurpose::Primary => "primary",
        CallPurpose::Title => "title",
        CallPurpose::Compaction => "compaction",
        CallPurpose::AutoClassifier => "auto_classifier",
        CallPurpose::Probe => "probe",
        other => return format!("{other:?}"),
    }
    .to_owned()
}

/// Limit kind as a stable lowercase name; unknown variants keep their Debug form.
fn limit_name(kind: LimitKind) -> String {
    match kind {
        LimitKind::Rate => "rate",
        LimitKind::Token => "token",
        LimitKind::Quota => "quota",
        other => return format!("{other:?}"),
    }
    .to_owned()
}

/// Recovery hint as a stable lowercase name; unknown variants keep their Debug form.
fn recovery_name(hint: TerminalRecoveryHint) -> String {
    match hint {
        TerminalRecoveryHint::Rebind => "rebind",
        TerminalRecoveryHint::CompactContext => "compact_context",
        other => return format!("{other:?}"),
    }
    .to_owned()
}

/// Stop reason as a stable lowercase name; unknown reasons keep their own text.
fn finish_name(finish: &StopReason) -> String {
    match finish {
        StopReason::EndTurn => "end_turn",
        StopReason::MaxTokens => "max_tokens",
        StopReason::StopSequence => "stop_sequence",
        StopReason::ToolUse => "tool_use",
        StopReason::PauseTurn => "pause_turn",
        StopReason::Compaction => "compaction",
        StopReason::Refusal => "refusal",
        StopReason::ContextWindowExceeded => "context_window_exceeded",
        StopReason::Other(reason) => return reason.clone(),
        other => return format!("{other:?}"),
    }
    .to_owned()
}

/// The summary list row of an attempt.
pub(crate) fn summary_view(attempt: &Attempt) -> SummaryView {
    SummaryView {
        id: attempt.id,
        kind: "attempt",
        method: attempt.method.clone(),
        url: url(attempt),
        provider: attempt.provider_id.clone(),
        model: Some(attempt.model_id.clone()),
        mode: None,
        session_id: attempt.session_id.clone().unwrap_or_default(),
        run_id: String::new(),
        turn_id: String::new(),
        message_id: None,
        attempt: Some(attempt.attempt),
        purpose: attempt.purpose.clone(),
        state: attempt.state.to_owned(),
        status_code: attempt.status_code,
        retried: attempt.retried,
        error: error_text(attempt.failure.as_ref()),
        started_at: attempt.started_at_ms,
        duration_ms: attempt.duration_ms,
        revision: attempt.revision,
        request_bytes: attempt.body.len(),
        response_bytes: response_bytes(attempt),
    }
}

/// The detail document of an attempt.
pub(crate) fn detail_view(attempt: &Attempt) -> Value {
    let response = attempt.failure.as_ref().or(attempt.reply.as_ref());
    let response_headers = attempt
        .failure
        .as_ref()
        .and_then(|failure| failure.get("headers"))
        .cloned()
        .unwrap_or_else(|| json!([]));
    let record = object(vec![
        ("id", Some(json!(attempt.id))),
        ("kind", Some(json!("attempt"))),
        ("method", Some(json!(attempt.method))),
        ("url", Some(json!(url(attempt)))),
        ("provider", text(attempt.provider_id.clone())),
        ("model", Some(json!(attempt.model_id))),
        ("attempt", Some(json!(attempt.attempt))),
        ("sessionId", text(attempt.session_id.clone())),
        ("purpose", text(attempt.purpose.clone())),
        (
            "retrySource",
            attempt.retry_source.map(|source| json!(source)),
        ),
        ("state", Some(json!(attempt.state))),
        (
            "statusCode",
            attempt.status_code.map(|status| json!(status)),
        ),
        ("retried", Some(json!(attempt.retried))),
        ("error", text(error_text(attempt.failure.as_ref()))),
        ("startedAt", attempt.started_at_ms.map(|at| json!(at))),
        ("completedAt", attempt.completed_at_ms.map(|at| json!(at))),
        ("durationMs", attempt.duration_ms.map(|ms| json!(ms))),
        ("revision", Some(json!(attempt.revision))),
        ("source", Some(json!(SOURCE))),
        ("syntheticHeaders", Some(json!(false))),
        ("requestHeaders", Some(json!(attempt.headers))),
        ("requestBody", Some(json!(lossy(&attempt.body)))),
        ("requestTruncated", Some(json!(attempt.body_truncated))),
        ("responseHeaders", Some(response_headers)),
        (
            "responseBody",
            Some(json!(response.map_or_else(
                || "{}".to_owned(),
                |value| serde_json::to_string_pretty(value).unwrap_or_else(|_| "{}".to_owned()),
            ))),
        ),
    ]);
    json!({
        "record": record,
        "pretty": Value::Null,
        "events": attempt.events,
    })
}

/// Case-insensitive token match over every text the attempt carries.
pub(crate) fn matches_query(attempt: &Attempt, query: &str) -> bool {
    let mut haystack = String::new();
    for value in [
        attempt.provider_id.as_deref(),
        Some(attempt.model_id.as_str()),
        attempt.session_id.as_deref(),
        attempt.purpose.as_deref(),
        Some(attempt.method.as_str()),
        Some(attempt.path.as_str()),
        attempt.query.as_deref(),
        attempt
            .status_code
            .map(|status| status.to_string())
            .as_deref(),
        error_text(attempt.failure.as_ref()).as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        haystack.push_str(value);
        haystack.push(' ');
    }
    haystack.push_str(&lossy(&attempt.body));
    view::matches_tokens(&haystack.to_lowercase(), query)
}

#[cfg(test)]
#[path = "../../../tests/unit/inspector/attempt.rs"]
mod tests;
