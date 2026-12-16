//! JSON shapes served to the network page.

use super::store::{Record, lossy};
use crate::inspector::pretty;
use serde::Serialize;
use serde_json::{Value, json};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SummaryView {
    pub(crate) id: u64,
    pub(crate) kind: &'static str,
    pub(crate) method: String,
    pub(crate) url: String,
    pub(crate) provider: Option<String>,
    pub(crate) model: Option<String>,
    pub(crate) mode: Option<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub(crate) session_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub(crate) run_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub(crate) turn_id: String,
    pub(crate) message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) attempt: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) purpose: Option<String>,
    pub(crate) state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) status_code: Option<u16>,
    #[serde(skip_serializing_if = "is_false")]
    pub(crate) retried: bool,
    pub(crate) error: Option<String>,
    pub(crate) started_at: Option<u128>,
    pub(crate) duration_ms: Option<u128>,
    pub(crate) revision: u64,
    pub(crate) request_bytes: usize,
    pub(crate) response_bytes: usize,
}

fn is_false(value: &bool) -> bool {
    !*value
}

pub(crate) fn summary_view(record: &Record) -> SummaryView {
    let provider = record.provider_id.as_deref().unwrap_or("unknown");
    let model = record.model_id.as_deref().unwrap_or("pending");
    SummaryView {
        id: record.id,
        kind: "model",
        method: "POST".to_owned(),
        url: format!("model://{provider}/{model}"),
        provider: record.provider_id.clone(),
        model: record.model_id.clone(),
        mode: record.mode.clone(),
        session_id: record.session_id.clone(),
        run_id: record.run_id.clone(),
        turn_id: record.turn_id.clone(),
        message_id: record.message_id.clone(),
        attempt: None,
        purpose: None,
        state: record.state().to_owned(),
        status_code: None,
        retried: false,
        error: record.error.clone(),
        started_at: Some(record.started_at_ms),
        duration_ms: record.duration_ms,
        revision: record.revision,
        request_bytes: record.request_body.len(),
        response_bytes: record.response_bytes(),
    }
}

fn request_body(record: &Record) -> (String, bool) {
    (lossy(&record.request_body), record.request_truncated)
}

fn request_headers(record: &Record) -> Vec<(String, String)> {
    let mut headers = vec![
        (
            "x-codeagent-capture".to_owned(),
            "agent-runtime/llm_request_pre_waterfall".to_owned(),
        ),
        (
            "x-codeagent-capture-kind".to_owned(),
            "event-derived".to_owned(),
        ),
        ("content-type".to_owned(), "application/json".to_owned()),
        ("accept".to_owned(), "text/event-stream".to_owned()),
        ("x-codeagent-session".to_owned(), record.session_id.clone()),
        ("x-codeagent-run".to_owned(), record.run_id.clone()),
        ("x-codeagent-turn".to_owned(), record.turn_id.clone()),
        (
            "x-codeagent-request-id".to_owned(),
            record.request_id.clone(),
        ),
        (
            "x-codeagent-query-source".to_owned(),
            record.query_source.clone(),
        ),
    ];
    headers.push((
        "x-codeagent-provider".to_owned(),
        record
            .provider_id
            .clone()
            .unwrap_or_else(|| "pending".to_owned()),
    ));
    headers.push((
        "x-codeagent-model".to_owned(),
        record
            .model_id
            .clone()
            .unwrap_or_else(|| "pending".to_owned()),
    ));
    if let Some(mode) = &record.mode {
        headers.push(("x-codeagent-mode".to_owned(), mode.clone()));
    }
    headers
}

fn response_headers(record: &Record) -> Vec<(String, String)> {
    let mut headers = vec![
        ("content-type".to_owned(), "text/event-stream".to_owned()),
        (
            "x-codeagent-capture".to_owned(),
            "agent-runtime/llm-request-pre-waterfall".to_owned(),
        ),
        (
            "x-codeagent-capture-kind".to_owned(),
            "event-derived".to_owned(),
        ),
    ];
    if let Some(outcome) = &record.outcome {
        headers.push(("x-codeagent-outcome".to_owned(), outcome.clone()));
    }
    headers
}

fn chunk_values(record: &Record) -> Vec<Value> {
    record
        .chunks
        .iter()
        .map(|chunk| {
            json!({
                "partId": chunk.part_id,
                "field": chunk.field,
                "chunk": chunk.chunk,
                "atMs": chunk.at_ms,
            })
        })
        .collect()
}

fn block_values(record: &Record) -> Vec<Value> {
    record
        .blocks
        .iter()
        .map(|block| {
            json!({
                "partId": block.part_id,
                "kind": block.kind,
                "text": block.text,
                "signature": block.signature,
                "callId": block.call_id,
                "tool": block.tool,
                "input": block.input,
                "startedAtMs": block.started_at_ms,
                "endedAtMs": block.ended_at_ms,
            })
        })
        .collect()
}

fn response_body(record: &Record) -> String {
    let body = json!({
        "outcome": record.outcome,
        "error": record.error,
        "chunks": chunk_values(record),
        "blocks": block_values(record),
        "truncated": record.response_truncated,
    });
    serde_json::to_string_pretty(&body).unwrap_or_else(|_| "{}".to_owned())
}

pub(crate) fn detail_view(record: &Record) -> Value {
    let (request_body, request_truncated) = request_body(record);
    json!({
        "record": {
            "id": record.id,
            "kind": "model",
            "method": "POST",
            "url": format!(
                "model://{}/{}",
                record.provider_id.as_deref().unwrap_or("unknown"),
                record.model_id.as_deref().unwrap_or("pending"),
            ),
            "provider": record.provider_id,
            "model": record.model_id,
            "mode": record.mode,
            "sessionId": record.session_id,
            "runId": record.run_id,
            "turnId": record.turn_id,
            "messageId": record.message_id,
            "requestId": record.request_id,
            "querySource": record.query_source,
            "state": record.state(),
            "error": record.error,
            "startedAt": record.started_at_ms,
            "replyStartedAt": record.reply_started_at_ms,
            "firstChunkAt": record.first_chunk_ms,
            "completedAt": record.completed_at_ms,
            "durationMs": record.duration_ms,
            "revision": record.revision,
            "source": "agent-runtime/llm-request-pre-waterfall",
            "syntheticHeaders": true,
            "requestHeaders": request_headers(record),
            "requestBody": request_body,
            "requestTruncated": request_truncated,
            "responseHeaders": response_headers(record),
            "responseBody": response_body(record),
            "responseTruncated": record.response_truncated,
        },
        "pretty": pretty::assemble(&record.chunks, &record.blocks),
        "events": event_values(record),
    })
}

fn event_values(record: &Record) -> Vec<Value> {
    let mut views = Vec::with_capacity(record.chunks.len() + record.blocks.len());
    for (index, chunk) in record.chunks.iter().enumerate() {
        views.push(json!({
            "kind": "chunk",
            "index": index,
            "partId": chunk.part_id,
            "field": chunk.field,
            "chunk": chunk.chunk,
            "atMs": chunk.at_ms,
        }));
    }
    for (index, block) in record.blocks.iter().enumerate() {
        views.push(json!({
            "kind": "block",
            "index": index,
            "partId": block.part_id,
            "field": block.kind,
            "text": block.text,
            "callId": block.call_id,
            "tool": block.tool,
            "input": block.input,
            "startedAtMs": block.started_at_ms,
            "endedAtMs": block.ended_at_ms,
        }));
    }
    views
}

pub(crate) fn matches_query(record: &Record, query: &str) -> bool {
    matches_tokens(&search_text(record), query)
}

/// Every whitespace-separated token of `query` appears in `haystack`.
pub(super) fn matches_tokens(haystack: &str, query: &str) -> bool {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return true;
    }
    query
        .split_whitespace()
        .all(|token| haystack.contains(token))
}

fn search_text(record: &Record) -> String {
    let mut haystack = String::new();
    for value in [
        Some(record.session_id.as_str()),
        Some(record.run_id.as_str()),
        Some(record.turn_id.as_str()),
        record.message_id.as_deref(),
        record.provider_id.as_deref(),
        record.model_id.as_deref(),
        record.mode.as_deref(),
        record.error.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        haystack.push_str(value);
        haystack.push(' ');
    }
    haystack.push_str(&lossy(&record.request_body));
    haystack.push(' ');
    for chunk in &record.chunks {
        haystack.push_str(&chunk.chunk);
        haystack.push(' ');
    }
    for block in &record.blocks {
        for value in [block.text.as_deref(), block.tool.as_deref()]
            .into_iter()
            .flatten()
        {
            haystack.push_str(value);
            haystack.push(' ');
        }
        if let Some(input) = &block.input {
            haystack.push_str(&input.to_string());
            haystack.push(' ');
        }
    }
    haystack.to_lowercase()
}
