use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use context_management_contracts::context_management::BoxFuture;
use context_management_contracts::context_management::session_management::compact::{
    CompactDirection, CompactError, CompactTrigger,
};
use context_management_contracts::context_management::session_management::context::RequestContext;
use context_management_contracts::context_management::session_management::session::{
    Message, MessageBlock, MessageId, MessageKind, MessageRevision, MessageRole,
};
use context_management_contracts::execution_and_scheduling::agent_runtime::agentloop::QuerySource;
use context_management_contracts::model_management::model_access::ModelId;
use context_management_contracts::tools_and_extensions::tool_execution::ToolUseId;
use context_management_contracts::tools_and_extensions::tool_execution::ToolsContext;
use core_contracts::SessionId;

use super::*;
use crate::codeagent::compact_llm::prompt;

fn message(id: &str, role: MessageRole, text: &str) -> Message {
    Message {
        id: MessageId(id.to_owned()),
        uuid: format!("uuid-{id}"),
        role,
        kind: MessageKind::Conversation,
        content: vec![MessageBlock::Text(text.to_owned())],
        timestamp: "2026-12-03T00:00:00Z".to_owned(),
        model_response_id: None,
        usage: None,
        synthesized: false,
        is_api_error: false,
        stop_reason: None,
    }
}

fn tool_result(id: &str, content: &str) -> Message {
    Message {
        id: MessageId(id.to_owned()),
        uuid: format!("uuid-{id}"),
        role: MessageRole::Tool,
        kind: MessageKind::Conversation,
        content: vec![MessageBlock::ToolResult {
            tool_use_id: ToolUseId(format!("tool-{id}")),
            content: serde_json::Value::String(content.to_owned()),
            is_error: false,
        }],
        timestamp: "2026-12-03T00:00:00Z".to_owned(),
        model_response_id: None,
        usage: None,
        synthesized: false,
        is_api_error: false,
        stop_reason: None,
    }
}

fn conversation() -> Vec<Message> {
    vec![
        message("m1", MessageRole::User, "first request"),
        message("m2", MessageRole::Assistant, "first answer"),
        message("m3", MessageRole::User, "second request"),
        message("m4", MessageRole::Assistant, "second answer"),
    ]
}

fn request(messages: Vec<Message>) -> RequestContext {
    RequestContext {
        session_id: SessionId::from("session"),
        revision: MessageRevision {
            revision_id: "1".to_owned(),
        },
        model: ModelId("test-model".to_owned()),
        query_source: QuerySource("repl_main_thread".to_owned()),
        system_prompt: vec!["system instructions".to_owned()],
        messages,
        tools: ToolsContext::default(),
    }
}

#[derive(Default)]
struct FakeClient {
    results: Mutex<VecDeque<Result<String, CompactError>>>,
    prompts: Mutex<Vec<String>>,
    models: Mutex<Vec<String>>,
}

impl FakeClient {
    fn returning(text: &str) -> Arc<Self> {
        let client = Self::default();
        client
            .results
            .lock()
            .unwrap()
            .push_back(Ok(text.to_owned()));
        Arc::new(client)
    }

    fn failing(error: CompactError) -> Arc<Self> {
        let client = Self::default();
        client.results.lock().unwrap().push_back(Err(error));
        Arc::new(client)
    }

    fn sequence(results: Vec<Result<String, CompactError>>) -> Arc<Self> {
        let client = Self::default();
        client.results.lock().unwrap().extend(results);
        Arc::new(client)
    }

    fn prompts(&self) -> Vec<String> {
        self.prompts.lock().unwrap().clone()
    }

    fn models(&self) -> Vec<String> {
        self.models.lock().unwrap().clone()
    }
}

impl SummaryClient for FakeClient {
    fn summarize<'a>(
        &'a self,
        _session_id: &'a SessionId,
        model: &'a ModelId,
        system_prompt: &'a str,
        transcript: &'a str,
    ) -> BoxFuture<'a, Result<String, CompactError>> {
        self.prompts
            .lock()
            .unwrap()
            .push(format!("{system_prompt}\n{transcript}"));
        self.models.lock().unwrap().push(model.0.clone());
        let result = self
            .results
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Err(CompactError::Engine("fake client exhausted".to_owned())));
        Box::pin(async move { result })
    }
}

fn engine(client: Arc<FakeClient>) -> CompactLlm {
    CompactLlm::with_client(client)
}

fn compact(
    engine: &CompactLlm,
    request: &RequestContext,
    instructions: Option<&str>,
    direction: Option<CompactDirection>,
    message_id: Option<&str>,
) -> Result<String, CompactError> {
    futures_executor::block_on(engine.compact(
        &SessionId::from("session"),
        request,
        instructions.map(str::to_owned),
        direction,
        message_id.map(|id| MessageId(id.to_owned())),
    ))
}

#[test]
fn full_prompt_declares_no_tools_language_rules_and_eleven_sections() {
    let prompt = prompt::full_compact_prompt(Some("focus on the tests"));

    assert!(prompt.contains("TEXT ONLY"));
    assert!(prompt.contains("Do NOT call any tools"));
    assert!(prompt.contains("LANGUAGE RULE"));
    assert!(prompt.contains("1. Primary Request and Intent"));
    assert!(prompt.contains("11."));
    assert!(prompt.contains("focus on the tests"));
    assert!(prompt.contains("<analysis>"));
    assert!(prompt.contains("<summary>"));
}

#[test]
fn partial_prompts_select_the_documented_direction_semantics() {
    let up_to = prompt::partial_compact_prompt(CompactDirection::UpTo, None);
    assert!(up_to.contains("continuing session"));
    assert!(up_to.contains("newer messages that build on this context"));

    let from = prompt::partial_compact_prompt(CompactDirection::From, Some("recent work"));
    assert!(from.contains("RECENT"));
    assert!(from.contains("retained context"));
    assert!(from.contains("recent work"));
}

#[test]
fn format_compact_summary_strips_analysis_and_turns_summary_tags_into_a_title() {
    let raw =
        "<analysis>private draft</analysis>\n<summary>\n1. Primary Request: ship it\n</summary>";

    let formatted = prompt::format_compact_summary(raw);

    assert!(!formatted.contains("private draft"));
    assert!(!formatted.contains("<analysis>"));
    assert!(!formatted.contains("<summary>"));
    assert!(formatted.contains("Compact summary"));
    assert!(formatted.contains("1. Primary Request: ship it"));
}

#[test]
fn extract_raw_summary_returns_the_inner_summary_text() {
    let raw = "<analysis>draft</analysis><summary>hello world</summary>";

    assert_eq!(prompt::extract_raw_summary(raw), "hello world");
    assert_eq!(prompt::extract_raw_summary("plain"), "plain");
}

#[test]
fn message_selection_defaults_to_everything_and_splits_on_the_pivot() {
    let messages = conversation();

    assert_eq!(
        prompt::select_messages(&messages, None, None)
            .unwrap()
            .0
            .len(),
        4
    );

    let (summarized, kept) = prompt::select_messages(
        &messages,
        Some(CompactDirection::UpTo),
        Some(&MessageId("m2".into())),
    )
    .unwrap();
    // UpTo 只摘要分界消息之前（不含）的消息。
    assert_eq!(
        summarized
            .iter()
            .map(|m| m.id.0.as_str())
            .collect::<Vec<_>>(),
        ["m1"]
    );
    assert_eq!(
        kept.iter().map(|m| m.id.0.as_str()).collect::<Vec<_>>(),
        ["m2", "m3", "m4"]
    );
}

#[test]
fn up_to_excludes_the_pivot_message_and_from_includes_it() {
    let messages = conversation();
    let pivot = MessageId("m3".into());

    let (up_to, kept_after) =
        prompt::select_messages(&messages, Some(CompactDirection::UpTo), Some(&pivot)).unwrap();
    assert_eq!(
        up_to.iter().map(|m| m.id.0.as_str()).collect::<Vec<_>>(),
        ["m1", "m2"]
    );
    assert_eq!(
        kept_after
            .iter()
            .map(|m| m.id.0.as_str())
            .collect::<Vec<_>>(),
        ["m3", "m4"]
    );

    let (from, kept_before) =
        prompt::select_messages(&messages, Some(CompactDirection::From), Some(&pivot)).unwrap();
    assert_eq!(
        from.iter().map(|m| m.id.0.as_str()).collect::<Vec<_>>(),
        ["m3", "m4"]
    );
    assert_eq!(
        kept_before
            .iter()
            .map(|m| m.id.0.as_str())
            .collect::<Vec<_>>(),
        ["m1", "m2"]
    );
}

#[test]
fn empty_partial_segments_are_reported_as_not_enough_messages() {
    let messages = conversation();

    assert_eq!(
        prompt::select_messages(
            &messages,
            Some(CompactDirection::UpTo),
            Some(&MessageId("m1".into())),
        )
        .unwrap_err(),
        CompactError::NotEnoughMessages
    );
    let (summarized, kept) = prompt::select_messages(
        &messages,
        Some(CompactDirection::From),
        Some(&MessageId("m4".into())),
    )
    .unwrap();
    assert_eq!(
        summarized
            .iter()
            .map(|m| m.id.0.as_str())
            .collect::<Vec<_>>(),
        ["m4"]
    );
    assert_eq!(
        kept.iter().map(|m| m.id.0.as_str()).collect::<Vec<_>>(),
        ["m1", "m2", "m3"]
    );
}

#[test]
fn missing_pivot_is_a_validation_failure() {
    let messages = conversation();

    let error = prompt::select_messages(
        &messages,
        Some(CompactDirection::UpTo),
        Some(&MessageId("ghost".into())),
    )
    .unwrap_err();

    assert!(matches!(error, CompactError::ValidationFailed(message) if message.contains("ghost")));
}

#[test]
fn direction_and_pivot_must_be_provided_together() {
    let messages = conversation();
    let pivot = MessageId("m1".into());

    assert!(matches!(
        prompt::select_messages(&messages, Some(CompactDirection::UpTo), None),
        Err(CompactError::ValidationFailed(_))
    ));
    assert!(matches!(
        prompt::select_messages(&messages, None, Some(&pivot)),
        Err(CompactError::ValidationFailed(_))
    ));
}

#[test]
fn engine_rejects_fewer_than_two_messages() {
    let client = FakeClient::returning("summary");
    let request = request(vec![message("m1", MessageRole::User, "only one")]);

    assert_eq!(
        compact(&engine(client), &request, None, None, None).unwrap_err(),
        CompactError::NotEnoughMessages
    );
}

#[test]
fn engine_returns_the_model_summary_and_forwards_the_context_model() {
    let client = FakeClient::returning("SUMMARY TEXT");
    let request = request(conversation());

    let summary = compact(&engine(client.clone()), &request, None, None, None).unwrap();

    assert_eq!(summary, "SUMMARY TEXT");
    assert_eq!(client.models(), ["test-model"]);
    let prompt = &client.prompts()[0];
    assert!(prompt.contains("first request"));
    assert!(prompt.contains("second answer"));
    assert!(prompt.contains("system instructions"));
}

#[test]
fn engine_uses_the_partial_prompt_and_only_the_selected_segment() {
    let client = FakeClient::returning("SUMMARY");
    let request = request(conversation());

    compact(
        &engine(client.clone()),
        &request,
        Some("focus"),
        Some(CompactDirection::From),
        Some("m3"),
    )
    .unwrap();

    let prompt = &client.prompts()[0];
    assert!(prompt.contains("RECENT"));
    assert!(prompt.contains("second request"));
    assert!(prompt.contains("second answer"));
    assert!(!prompt.contains("first request"));
}

#[test]
fn engine_rejects_blank_or_api_error_summaries() {
    for summary in ["   ", "API Error: rate limited"] {
        let client = FakeClient::returning(summary);
        let request = request(conversation());

        let error = compact(&engine(client), &request, None, None, None).unwrap_err();
        assert!(
            matches!(
                error,
                CompactError::Engine(_) | CompactError::ValidationFailed(_)
            ),
            "{summary}"
        );
    }
}

#[test]
fn engine_maps_client_failures_and_records_a_failed_total_timing() {
    let client = FakeClient::failing(CompactError::Engine("boom".to_owned()));
    let request = request(conversation());
    let llm = engine(client);

    assert_eq!(
        compact(&llm, &request, None, None, None).unwrap_err(),
        CompactError::Engine("boom".to_owned())
    );

    let records = llm.recent_timing_records();
    assert_eq!(
        records.last().map(|record| record.kind.as_str()),
        Some("total")
    );
    assert!(records.last().is_some_and(|record| !record.ok));
}

fn tool_conversation() -> Vec<Message> {
    vec![
        message("m1", MessageRole::User, "start"),
        tool_result("t1", "old result"),
        tool_result("t2", "recent one"),
        tool_result("t3", "recent two"),
    ]
}

#[test]
fn prompt_too_long_trims_historical_tool_results_and_retries_once() {
    let client = FakeClient::sequence(vec![
        Err(CompactError::PromptTooLong),
        Ok("RECOVERED SUMMARY".to_owned()),
    ]);
    let request = request(tool_conversation());

    let summary = compact(&engine(client.clone()), &request, None, None, None).unwrap();

    assert_eq!(summary, "RECOVERED SUMMARY");
    let prompts = client.prompts();
    assert_eq!(prompts.len(), 2);
    assert!(prompts[0].contains("old result"));
    assert!(prompts[1].contains("[tool_result content omitted to fit the prompt]"));
    assert!(prompts[1].contains("recent one"));
    assert!(prompts[1].contains("recent two"));
}

#[test]
fn prompt_too_long_after_two_recoveries_returns_prompt_too_long() {
    let client = FakeClient::sequence(vec![
        Err(CompactError::PromptTooLong),
        Err(CompactError::PromptTooLong),
        Err(CompactError::PromptTooLong),
    ]);
    let request = request(conversation());

    let error = compact(&engine(client.clone()), &request, None, None, None).unwrap_err();

    assert_eq!(error, CompactError::PromptTooLong);
    assert_eq!(client.prompts().len(), 3);
}

#[test]
fn timing_ring_keeps_only_the_latest_records_and_records_steps() {
    let timing = CompactTiming::with_capacity(3);
    let mut handle = timing.start(CompactStrategy::Auto, CompactTrigger::Manual);
    timing.record_step(&mut handle, "pre_hooks", 12, true);
    timing.record_step(&mut handle, "llm_summary", 34, false);

    assert!(
        timing
            .recent_records()
            .iter()
            .any(|record| record.step == "llm_summary")
    );
    timing.end(handle);

    let records = timing.recent_records();
    assert_eq!(records.len(), 3);
    assert_eq!(records.last().unwrap().step, "total");
    assert!(!records.last().unwrap().ok);
    assert_eq!(records[1].duration_ms, 34);
}
