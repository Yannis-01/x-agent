use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use context_management_contracts::BoxFuture;
use context_management_contracts::CancellationToken;
use context_management_contracts::QuerySource;
use context_management_contracts::context::RequestContext;
use context_management_contracts::session::{MessageId, MessageRevision};
use context_management_contracts::session_management::compact::{
    CompactDirection, CompactError, CompactSummary, CompactTrigger,
};
use core_contracts::{ModelRef, SessionId};
use futures_util::FutureExt;
use model_access_contracts::inference::{
    AdapterMessage, ContentBlock, MessageContent, Role, SystemBlock,
};

use super::*;
use crate::codeagent::compact_llm::prompt;

#[test]
fn summary_output_budget_matches_the_design() {
    assert_eq!(SUMMARY_MAX_OUTPUT_TOKENS, 20_000);
}

fn message(role: Role, text: &str) -> AdapterMessage {
    AdapterMessage {
        role,
        content: MessageContent::Text(text.to_owned()),
    }
}

fn tool_result(id: &str, content: &str) -> AdapterMessage {
    AdapterMessage {
        role: Role::User,
        content: MessageContent::Blocks(vec![ContentBlock::ToolResult {
            tool_use_id: id.to_owned(),
            content: Some(MessageContent::Text(content.to_owned())),
            is_error: Some(false),
            cache_control: None,
        }]),
    }
}

fn conversation() -> Vec<AdapterMessage> {
    vec![
        message(Role::User, "first request"),
        message(Role::Assistant, "first answer"),
        message(Role::User, "second request"),
        message(Role::Assistant, "second answer"),
    ]
}

fn request(messages: Vec<AdapterMessage>) -> RequestContext {
    RequestContext {
        session_id: SessionId::from("session"),
        revision: MessageRevision {
            revision_id: "1".to_owned(),
        },
        model: ModelRef {
            provider_id: Some("test".to_owned()),
            model_id: "test-model".to_owned(),
        },
        query_source: QuerySource("repl_main_thread".to_owned()),
        system: vec![SystemBlock {
            text: "system instructions".to_owned(),
            cache_control: None,
        }],
        messages,
        tools: Vec::new(),
    }
}

#[derive(Default)]
struct FakeClient {
    results: Mutex<VecDeque<Result<String, CompactError>>>,
    calls: Mutex<Vec<(String, String)>>,
    models: Mutex<Vec<String>>,
    trace: Mutex<Option<Result<String, CompactError>>>,
    /// 设置后，pass 1 的摘要调用一直等到令牌取消才返回。
    summary_gate: Mutex<Option<CancellationToken>>,
    /// 设置后，第 12 节的轨迹调用一直等到令牌取消才返回。
    trace_gate: Mutex<Option<CancellationToken>>,
    /// 每次模型调用返回的输出 token，用于验证 CompactSummary 累计。
    output_tokens: u64,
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
        self.calls_of(false)
            .into_iter()
            .map(|(system, transcript)| format!("{system}\n{transcript}"))
            .collect()
    }

    /// pass 2 的调用（第 12 节轨迹），与 pass 1 分开断言。
    fn traces(&self) -> Vec<String> {
        self.calls_of(true)
            .into_iter()
            .map(|(_, transcript)| transcript)
            .collect()
    }

    fn calls_of(&self, trace: bool) -> Vec<(String, String)> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(system, _)| is_trace_prompt(system) == trace)
            .cloned()
            .collect()
    }

    fn models(&self) -> Vec<String> {
        self.models.lock().unwrap().clone()
    }

    fn systems(&self) -> Vec<String> {
        self.calls_of(false)
            .into_iter()
            .map(|(system, _)| system)
            .collect()
    }

    fn transcripts(&self) -> Vec<String> {
        self.calls_of(false)
            .into_iter()
            .map(|(_, transcript)| transcript)
            .collect()
    }
}

fn is_trace_prompt(system: &str) -> bool {
    system.contains("Write ONLY the final section")
}

impl SummaryClient for FakeClient {
    fn summarize<'a>(
        &'a self,
        _session_id: &'a SessionId,
        model: &'a ModelRef,
        system_prompt: &'a str,
        transcript: &'a str,
    ) -> BoxFuture<'a, Result<CompactSummary, CompactError>> {
        self.calls
            .lock()
            .unwrap()
            .push((system_prompt.to_owned(), transcript.to_owned()));
        if is_trace_prompt(system_prompt) {
            let result = self
                .trace
                .lock()
                .unwrap()
                .clone()
                // 默认让 pass 2 降级，既有用例只断言 pass 1 的摘要正文。
                .unwrap_or_else(|| Err(CompactError::Engine("no trace in this test".to_owned())))
                .map(|text| CompactSummary {
                    text,
                    output_tokens: self.output_tokens,
                });
            let gate = self.trace_gate.lock().unwrap().clone();
            return Box::pin(async move {
                if let Some(gate) = gate {
                    gate.cancelled().await;
                }
                result
            });
        }
        self.models.lock().unwrap().push(model.model_id.clone());
        let result = self
            .results
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Err(CompactError::Engine("fake client exhausted".to_owned())))
            .map(|text| CompactSummary {
                text,
                output_tokens: self.output_tokens,
            });
        let gate = self.summary_gate.lock().unwrap().clone();
        Box::pin(async move {
            if let Some(gate) = gate {
                gate.cancelled().await;
            }
            result
        })
    }
}

fn engine(client: Arc<FakeClient>) -> CompactLlm {
    CompactLlm::with_client(client)
}

#[test]
fn engine_returns_pass_and_trace_output_tokens() {
    let client = FakeClient {
        output_tokens: 13,
        ..Default::default()
    };
    client
        .results
        .lock()
        .unwrap()
        .push_back(Ok("<summary>done</summary>".to_owned()));
    *client.trace.lock().unwrap() = Some(Ok("<summary>trace</summary>".to_owned()));
    let summary = futures_executor::block_on(engine(Arc::new(client)).compact(
        &SessionId::from("session"),
        &request(conversation()),
        None,
        None,
        None,
    ))
    .expect("summary with usage");
    assert!(summary.text.contains("done"));
    assert!(summary.text.contains("trace"));
    assert_eq!(summary.output_tokens, 26);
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
    .map(|summary| summary.text)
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
fn extract_raw_summary_returns_the_inner_summary_text() {
    let raw = "<analysis>draft</analysis><summary>hello world</summary>";

    assert_eq!(prompt::extract_raw_summary(raw), "hello world");
    assert_eq!(prompt::extract_raw_summary("plain"), "plain");
}

#[test]
fn engine_compacts_a_single_message_and_rejects_an_empty_range() {
    // 只要摘要段里有消息就能压：部分压缩只剩 1 条时不该被判 NotEnoughMessages。
    let client = FakeClient::returning("summary");
    let single = request(vec![message(Role::User, "only one")]);
    assert_eq!(
        compact(&engine(client), &single, None, None, None).unwrap(),
        "summary"
    );

    let empty = request(Vec::new());
    assert_eq!(
        compact(
            &engine(FakeClient::returning("summary")),
            &empty,
            None,
            None,
            None
        )
        .unwrap_err(),
        CompactError::NotEnoughMessages
    );
}

#[test]
fn engine_appends_the_recent_interaction_trace_as_section_twelve() {
    let client = FakeClient::sequence(vec![Ok("1. Primary Request: rework compaction".to_owned())]);
    *client.trace.lock().unwrap() = Some(Ok("12. Recent Interaction Trace:\n- traced".to_owned()));
    let transcript = request(conversation());

    let summary = compact(&engine(client.clone()), &transcript, None, None, None).unwrap();

    assert!(summary.contains("1. Primary Request: rework compaction"));
    assert!(summary.contains("12. Recent Interaction Trace:"));
    // pass 2 只吃最近 3 轮用户查询，且不含系统提示词。
    let traces = client.traces();
    assert_eq!(traces.len(), 1);
    assert!(traces[0].contains("first request"));
}

#[test]
fn engine_keeps_the_summary_when_the_trace_pass_fails() {
    let client = FakeClient::sequence(vec![Ok("1. Primary Request: rework compaction".to_owned())]);
    *client.trace.lock().unwrap() = Some(Err(CompactError::PromptTooLong));
    let request = request(conversation());

    let summary = compact(&engine(client), &request, None, None, None).unwrap();

    assert_eq!(summary, "1. Primary Request: rework compaction");
}

#[test]
fn recent_window_covers_the_last_three_user_queries_and_skips_tool_results() {
    let messages = vec![
        message(Role::User, "q1"),
        message(Role::Assistant, "a1"),
        tool_result("t1", "tool output"),
        message(Role::User, "q2"),
        message(Role::Assistant, "a2"),
        message(Role::User, "q3"),
        message(Role::Assistant, "a3"),
        message(Role::User, "q4"),
        message(Role::Assistant, "a4"),
    ];

    let window = recent_user_query_window(&messages, 3).unwrap();

    assert_eq!(window.start, 3);
    assert_eq!(window.end, messages.len());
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
fn engine_keeps_system_instructions_and_untrusted_transcript_in_separate_roles() {
    let client = FakeClient::returning("SUMMARY");
    let request = request(conversation());

    compact(&engine(client.clone()), &request, None, None, None).unwrap();

    assert!(client.systems()[0].contains("system instructions"));
    assert!(client.transcripts()[0].contains("first request"));
    assert!(!client.transcripts()[0].contains("system instructions"));
}

#[test]
fn engine_uses_the_partial_prompt_and_sends_all_messages_for_from() {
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
    // 当前契约的请求快照不含消息 ID，引擎按 compact 给定的消息全量摘要。
    assert!(prompt.contains("first request"));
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

fn tool_conversation() -> Vec<AdapterMessage> {
    vec![
        message(Role::User, "start"),
        tool_result("t1", "old result"),
        tool_result("t2", "recent one"),
        tool_result("t3", "recent two"),
        message(Role::User, "next request"),
        message(Role::Assistant, "next answer"),
    ]
}

#[test]
fn prompt_too_long_trims_historical_tool_results_and_retries_once() {
    let client = FakeClient::sequence(vec![
        Err(CompactError::PromptTooLong),
        Ok("RECOVERED SUMMARY".to_owned()),
    ]);
    let old_result = "x".repeat(300_000);
    let mut messages = tool_conversation();
    messages[1] = tool_result("t1", &old_result);
    let request = request(messages);

    let summary = compact(&engine(client.clone()), &request, None, None, None).unwrap();

    assert_eq!(summary, "RECOVERED SUMMARY");
    let prompts = client.prompts();
    assert_eq!(prompts.len(), 2);
    assert!(prompts[0].contains(&old_result));
    assert!(!prompts[1].contains(&old_result));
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
    let request = request(tool_conversation());

    let error = compact(&engine(client.clone()), &request, None, None, None).unwrap_err();

    assert_eq!(error, CompactError::PromptTooLong);
    assert_eq!(client.prompts().len(), 3);
}

#[test]
fn prompt_too_long_without_trimmable_history_stops_without_resending() {
    let client = FakeClient::sequence(vec![
        Err(CompactError::PromptTooLong),
        Err(CompactError::PromptTooLong),
    ]);
    let request = request(conversation());

    let error = compact(&engine(client.clone()), &request, None, None, None).unwrap_err();

    assert_eq!(error, CompactError::PromptTooLong);
    assert_eq!(client.prompts().len(), 1);
}

#[test]
fn exhaustion_after_the_response_started_is_not_prompt_too_long() {
    // 提示词是否过长在模型开始回答之前就已确定：已经开始输出后的资源耗尽是响应被截断。
    assert_eq!(
        stream_failure(ErrorCategory::ResourceExhausted, true),
        CompactError::Engine("summary response exceeded the model transport byte limit".to_owned())
    );
    assert_eq!(
        stream_failure(ErrorCategory::ResourceExhausted, false),
        CompactError::PromptTooLong
    );
    assert_eq!(
        stream_failure(ErrorCategory::Timeout, true),
        CompactError::Engine("summary model call failed: Timeout".to_owned())
    );
}

#[test]
fn a_response_cut_mid_stream_is_not_retried_as_prompt_too_long() {
    let error =
        CompactError::Engine("summary response exceeded the model transport byte limit".to_owned());
    let client = FakeClient::sequence(vec![Err(error.clone()), Ok("unused".to_owned())]);

    let outcome = compact(
        &engine(client.clone()),
        &request(tool_conversation()),
        None,
        None,
        None,
    );

    assert_eq!(outcome, Err(error));
    assert_eq!(
        client.prompts().len(),
        1,
        "响应被截断时不重发裁剪后的提示词"
    );
}

#[test]
fn large_transcripts_retain_all_messages() {
    let huge = "x".repeat(300_000);
    let messages = vec![
        message(Role::User, &huge),
        message(Role::Assistant, "tail stays"),
    ];

    let (_, transcript) = prompt::build_messages(&[], &messages, None, None);

    assert!(transcript.contains(&huge));
    assert!(transcript.contains("tail stays"));
}

#[tokio::test]
async fn a_failed_summary_does_not_wait_for_the_trace_call() {
    let client = FakeClient::failing(CompactError::Engine("boom".to_owned()));
    // 两次调用先都挂起，保证摘要失败时轨迹调用已经在进行中。
    let summary_gate = CancellationToken::new();
    let trace_gate = CancellationToken::new();
    *client.summary_gate.lock().unwrap() = Some(summary_gate.clone());
    *client.trace_gate.lock().unwrap() = Some(trace_gate.clone());
    let llm = engine(client.clone());
    let request = request(conversation());
    let session_id = SessionId::from("session");

    let mut compaction = Box::pin(llm.compact(&session_id, &request, None, None, None));
    assert!(
        compaction.as_mut().now_or_never().is_none(),
        "压缩在等待两次模型调用"
    );
    assert_eq!(client.traces().len(), 1, "轨迹调用与摘要调用并发发出");

    // 摘要失败，轨迹调用仍然挂起。
    summary_gate.cancel();
    let started = Instant::now();
    let outcome = tokio::time::timeout(Duration::from_secs(5), compaction)
        .await
        .expect("摘要失败后不应继续等待轨迹调用")
        .unwrap_err();

    assert_eq!(outcome, CompactError::Engine("boom".to_owned()));
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "摘要失败后应立即返回，实际等待了 {:?}",
        started.elapsed()
    );
    assert!(!trace_gate.is_cancelled(), "被丢弃的轨迹调用不需要外部收尾");
}

#[test]
fn timing_ring_keeps_only_the_latest_records_and_records_steps() {
    let timing = CompactTiming::with_capacity(3);
    let mut handle = timing.start(CompactStrategy::Auto, CompactTrigger::Manual);
    timing.record_step(&mut handle, "pre_hooks", 12, true);
    timing.record_step(&mut handle, "llm_summary", 34, false);
    timing.record_step(&mut handle, "post_hooks", 5, true);

    assert!(
        timing
            .recent_records()
            .iter()
            .any(|record| record.step == "llm_summary")
    );
    timing.end(handle);

    let records = timing.recent_records();
    assert_eq!(records.len(), 3);
    // 容量 3：最早的 pre_hooks 被淘汰，只保留最近两条步骤与 total。
    assert_eq!(records[0].step, "llm_summary");
    assert_eq!(records[1].step, "post_hooks");
    assert_eq!(records.last().unwrap().step, "total");
    assert!(!records.last().unwrap().ok);
    assert_eq!(records[0].duration_ms, 34);
}
