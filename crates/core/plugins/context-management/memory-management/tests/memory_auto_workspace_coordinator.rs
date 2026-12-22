use std::{
    fs,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use codeagent_plugin_memory_management::memory_auto_workspace::{
    AutoWorkspaceConfig, ExtractionOutcome, ExtractionRequest, ForkExecutor, MemoryAutoWorkspace,
    MemoryAutoWorkspaceEventEmitter, SessionSystemMessageEmitter, TurnEndRequest,
};
use context_management_contracts::memory::{
    GateDecision, GateReason, MemoryDeletePayload, MemoryError, MemoryToolCall,
    MemoryTranscriptMessage, MemoryWritePayload, MessageRole, TriggerSource,
};
use context_management_contracts::{BoxFuture, CancellationToken};

fn msg(id: &str, role: MessageRole, text: &str) -> MemoryTranscriptMessage {
    MemoryTranscriptMessage {
        id: id.into(),
        role,
        text: text.into(),
        timestamp_ms: 1_i64,
        subtype: None,
        tool_calls: Vec::new(),
    }
}

#[derive(Default)]
struct RecordingEvents {
    writes: Arc<Mutex<Vec<MemoryWritePayload>>>,
}

impl MemoryAutoWorkspaceEventEmitter for RecordingEvents {
    fn emit_write(&self, payload: MemoryWritePayload) {
        self.writes.lock().unwrap().push(payload);
    }
    fn emit_delete(&self, _: MemoryDeletePayload) {}
}

#[derive(Default)]
struct RecordingMessages {
    messages: Arc<Mutex<Vec<(String, String, String)>>>,
}

impl SessionSystemMessageEmitter for RecordingMessages {
    fn append_system_message<'a>(
        &'a self,
        session_id: &'a str,
        subtype: &'a str,
        text: String,
    ) -> BoxFuture<'a, ()> {
        let session_id = session_id.to_owned();
        let subtype = subtype.to_owned();
        let messages = Arc::clone(&self.messages);
        Box::pin(async move {
            messages.lock().unwrap().push((session_id, subtype, text));
        })
    }
}

enum FakeOutcome {
    WriteFile,
    Empty,
    Fail,
    Delay(u64),
    DelayFail(u64),
    PartialWriteAndFail,
}

struct FakeExecutor {
    calls: Arc<AtomicUsize>,
    outcome: FakeOutcome,
}

impl ForkExecutor for FakeExecutor {
    fn extract<'a>(
        &'a self,
        request: ExtractionRequest,
    ) -> BoxFuture<'a, Result<ExtractionOutcome, MemoryError>> {
        let calls = Arc::clone(&self.calls);
        let memory_dir = request.memory_dir.clone();
        let code = match &self.outcome {
            FakeOutcome::WriteFile => 0_u8,
            FakeOutcome::Empty | FakeOutcome::Delay(_) => 1_u8,
            FakeOutcome::Fail => 2_u8,
            FakeOutcome::PartialWriteAndFail => 3_u8,
            FakeOutcome::DelayFail(_) => 4_u8,
        };
        let delay_ms = match &self.outcome {
            FakeOutcome::Delay(ms) | FakeOutcome::DelayFail(ms) => *ms,
            _ => 0_u64,
        };
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            if delay_ms > 0_u64 {
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            }
            match code {
                0_u8 => {
                    let topic = format!("{memory_dir}/topic.md");
                    fs::write(&topic, "---\ntype: project\ndescription: saved\n---\nbody").unwrap();
                    let memory_md = format!("{memory_dir}/MEMORY.md");
                    let existing = fs::read_to_string(&memory_md).unwrap_or_default();
                    fs::write(
                        memory_md,
                        format!("{existing}- [Saved](topic.md) — saved\n"),
                    )
                    .unwrap();
                    Ok(ExtractionOutcome {
                        written_files: vec!["topic.md".into()],
                        summary: Some("saved".into()),
                    })
                }
                1_u8 => Ok(ExtractionOutcome::default()),
                2_u8 => Err(MemoryError::Internal("fork failed".into())),
                3_u8 => {
                    let partial = format!("{memory_dir}/partial_topic.md");
                    fs::write(
                        &partial,
                        "---\ntype: project\ndescription: partial\n---\nbody",
                    )
                    .unwrap();
                    let nested = format!("{memory_dir}/nested/new_topic.md");
                    fs::create_dir_all(format!("{memory_dir}/nested")).unwrap();
                    fs::write(&nested, "nested partial").unwrap();
                    let existing = format!("{memory_dir}/existing.md");
                    fs::write(&existing, "modified existing").unwrap();
                    let memory_md = format!("{memory_dir}/MEMORY.md");
                    fs::write(&memory_md, "- [Partial](partial_topic.md)\n").unwrap();
                    Err(MemoryError::Internal("partial fork failed".into()))
                }
                _ => Err(MemoryError::Internal("fork failed".into())),
            }
        })
    }
}

fn request(dir: &str, memory_dir: &str, raw: Vec<MemoryTranscriptMessage>) -> TurnEndRequest {
    TurnEndRequest {
        session_id: "s1".into(),
        directory: dir.into(),
        memory_dir: memory_dir.into(),
        raw_delta: raw,
        context_pressure_ratio: 0.0_f64,
        trigger_source: TriggerSource::OrdinaryTurn,
        now_ms: 1_000_i64,
        is_subagent: false,
        signal: CancellationToken::new(),
    }
}

fn config() -> AutoWorkspaceConfig {
    let mut base = AutoWorkspaceConfig::default();
    base.gate.normal_delta_tokens = 1_i64;
    base.gate.high_delta_tokens = 100_000_i64;
    AutoWorkspaceConfig {
        idle_timeout_ms: 200_i64,
        headless: true,
        ..base
    }
}

fn setup() -> (
    tempfile::TempDir,
    MemoryAutoWorkspace,
    Arc<RecordingEvents>,
    Arc<RecordingMessages>,
) {
    let temp = tempfile::tempdir().unwrap();
    let events = Arc::new(RecordingEvents::default());
    let messages = Arc::new(RecordingMessages::default());
    let workspace = MemoryAutoWorkspace::new(config())
        .with_event_emitter(events.clone())
        .with_message_emitter(messages.clone());
    (temp, workspace, events, messages)
}

#[tokio::test]
async fn success_extracts_emits_events_and_advances_cursor() {
    let (temp, workspace, events, messages) = setup();
    let dir = temp.path().to_string_lossy().into_owned();
    let memory_dir = temp.path().join("memory");
    fs::create_dir_all(&memory_dir).unwrap();
    let memory_dir_text = memory_dir.to_string_lossy().into_owned();
    fs::write(
        memory_dir.join("MEMORY.md"),
        "- [Gone](gone.md) — dangling\n",
    )
    .unwrap();
    let executor = FakeExecutor {
        calls: Arc::new(AtomicUsize::new(0)),
        outcome: FakeOutcome::WriteFile,
    };
    let outcome = workspace
        .run_turn_end(
            request(
                &dir,
                &memory_dir_text,
                vec![msg("u1", MessageRole::User, "remember")],
            ),
            &executor,
        )
        .await
        .unwrap();
    assert!(outcome.extracted);
    assert!(outcome.gate.decision == GateDecision::Enqueue);
    let writes = events.writes.lock().unwrap();
    assert_eq!(writes.len(), 1_usize);
    assert_eq!(writes[0].filename, "topic.md");
    assert_eq!(writes[0].memory_type, "project");
    let saved = messages.messages.lock().unwrap();
    assert_eq!(saved.len(), 1_usize);
    assert_eq!(saved[0].1, "memory_saved");
    assert!(saved[0].2.contains("topic.md"));
    let covered = workspace.covered_range("s1");
    assert_eq!(covered.cursor_uuid.as_deref(), Some("u1"));
    assert_eq!(covered.ranges, vec![("u1".into(), "u1".into())]);
    let index = fs::read_to_string(memory_dir.join("MEMORY.md")).unwrap();
    assert!(!index.contains("gone.md"));
}

#[tokio::test]
async fn subagent_guard_and_mutual_exclusion_skip_fork() {
    let (temp, workspace, _events, _messages) = setup();
    let dir = temp.path().to_string_lossy().into_owned();
    let memory_dir = temp.path().join("memory").to_string_lossy().into_owned();
    let calls = Arc::new(AtomicUsize::new(0));
    let executor = FakeExecutor {
        calls: Arc::clone(&calls),
        outcome: FakeOutcome::Empty,
    };
    let mut subagent = request(
        &dir,
        &memory_dir,
        vec![msg("u1", MessageRole::User, "remember")],
    );
    subagent.is_subagent = true;
    let outcome = workspace.run_turn_end(subagent, &executor).await.unwrap();
    assert!(!outcome.extracted);
    assert_eq!(calls.load(Ordering::SeqCst), 0_usize);

    let mut message = msg("u1", MessageRole::User, "remember");
    message.tool_calls.push(MemoryToolCall {
        name: "Write".into(),
        file_path: Some(format!("{memory_dir}/topic.md")),
    });
    let outcome = workspace
        .run_turn_end(request(&dir, &memory_dir, vec![message]), &executor)
        .await
        .unwrap();
    assert!(outcome.mutual_exclusion);
    assert!(!outcome.extracted);
    assert_eq!(calls.load(Ordering::SeqCst), 0_usize);
    let covered = workspace.covered_range("s1");
    assert_eq!(covered.cursor_uuid.as_deref(), Some("u1"));
}

#[tokio::test]
async fn compact_trigger_hard_attempt_does_not_advance_cursor() {
    let (temp, workspace, _events, _messages) = setup();
    let dir = temp.path().to_string_lossy().into_owned();
    let memory_dir = temp.path().join("memory").to_string_lossy().into_owned();
    let executor = FakeExecutor {
        calls: Arc::new(AtomicUsize::new(0)),
        outcome: FakeOutcome::Empty,
    };
    let mut compact = request(
        &dir,
        &memory_dir,
        vec![msg("u1", MessageRole::User, "remember")],
    );
    compact.trigger_source = TriggerSource::Compact;
    let outcome = workspace.run_turn_end(compact, &executor).await.unwrap();
    assert!(outcome.extracted);
    assert_eq!(outcome.gate.decision, GateDecision::HardAttempt);
    assert_eq!(outcome.gate.reason, GateReason::CompactTrigger);
    let covered = workspace.covered_range("s1");
    assert_eq!(covered.cursor_uuid, None);
    assert!(covered.ranges.is_empty());
}

#[tokio::test]
async fn failure_counts_breaker_then_cooldown_retry_succeeds() {
    let (temp, workspace, _events, _messages) = setup();
    let dir = temp.path().to_string_lossy().into_owned();
    let memory_dir = temp.path().join("memory").to_string_lossy().into_owned();
    let fail_calls = Arc::new(AtomicUsize::new(0));
    let failing = FakeExecutor {
        calls: Arc::clone(&fail_calls),
        outcome: FakeOutcome::Fail,
    };
    for (index, now) in [(0_u32, 1_000_i64), (1_u32, 2_000_i64), (2_u32, 3_000_i64)] {
        let mut item = request(
            &dir,
            &memory_dir,
            vec![msg("u1", MessageRole::User, "remember")],
        );
        item.now_ms = now;
        let result = workspace.run_turn_end(item, &failing).await;
        assert!(result.is_err(), "failure {index}");
        assert_eq!(workspace.covered_range("s1").cursor_uuid, None);
    }
    assert_eq!(fail_calls.load(Ordering::SeqCst), 3_usize);

    let mut cooling = request(
        &dir,
        &memory_dir,
        vec![msg("u1", MessageRole::User, "remember")],
    );
    cooling.now_ms = 4_000_i64;
    let outcome = workspace.run_turn_end(cooling, &failing).await.unwrap();
    assert_eq!(outcome.gate.decision, GateDecision::Skip);
    assert_eq!(outcome.gate.reason, GateReason::CircuitBreaker);
    assert_eq!(fail_calls.load(Ordering::SeqCst), 3_usize);

    let retry_calls = Arc::new(AtomicUsize::new(0));
    let retry_executor = FakeExecutor {
        calls: Arc::clone(&retry_calls),
        outcome: FakeOutcome::Empty,
    };
    let mut retry = request(
        &dir,
        &memory_dir,
        vec![msg("u1", MessageRole::User, "remember")],
    );
    retry.now_ms = 3_000_i64 + 600_000_i64;
    let outcome = workspace
        .run_turn_end(retry, &retry_executor)
        .await
        .unwrap();
    assert!(outcome.extracted);
    assert_eq!(retry_calls.load(Ordering::SeqCst), 1_usize);
    assert_eq!(
        workspace.covered_range("s1").cursor_uuid.as_deref(),
        Some("u1")
    );
}

#[tokio::test]
async fn idle_timeout_fails_and_does_not_advance_cursor() {
    let (temp, workspace, _events, _messages) = setup();
    let dir = temp.path().to_string_lossy().into_owned();
    let memory_dir = temp.path().join("memory").to_string_lossy().into_owned();
    let calls = Arc::new(AtomicUsize::new(0));
    let slow = FakeExecutor {
        calls: Arc::clone(&calls),
        outcome: FakeOutcome::Delay(120_u64),
    };
    let mut config = config();
    config.idle_timeout_ms = 20_i64;
    workspace.update_config(config);
    let result = workspace
        .run_turn_end(
            request(
                &dir,
                &memory_dir,
                vec![msg("u1", MessageRole::User, "remember")],
            ),
            &slow,
        )
        .await;
    assert!(result.is_err());
    assert_eq!(workspace.covered_range("s1").cursor_uuid, None);
    let _ = calls;
}

#[tokio::test]
async fn disabled_gate_returns_skip_without_fork() {
    let (temp, workspace, _events, _messages) = setup();
    let dir = temp.path().to_string_lossy().into_owned();
    let memory_dir = temp.path().join("memory").to_string_lossy().into_owned();
    let mut config = config();
    config.auto_memory_enabled = false;
    workspace.update_config(config);
    let calls = Arc::new(AtomicUsize::new(0));
    let executor = FakeExecutor {
        calls: Arc::clone(&calls),
        outcome: FakeOutcome::Empty,
    };
    let outcome = workspace
        .run_turn_end(
            request(
                &dir,
                &memory_dir,
                vec![msg("u1", MessageRole::User, "remember")],
            ),
            &executor,
        )
        .await
        .unwrap();
    assert_eq!(outcome.gate.decision, GateDecision::Skip);
    assert_eq!(calls.load(Ordering::SeqCst), 0_usize);
}

#[tokio::test]
async fn failed_extraction_rolls_back_new_and_modified_files() {
    let (temp, workspace, events, messages) = setup();
    let dir = temp.path().to_string_lossy().into_owned();
    let memory_dir = temp.path().join("memory");
    fs::create_dir_all(&memory_dir).unwrap();
    let memory_dir_text = memory_dir.to_string_lossy().into_owned();
    fs::write(memory_dir.join("MEMORY.md"), "- [Old](old.md)\n").unwrap();
    fs::write(memory_dir.join("old.md"), "old body").unwrap();
    fs::write(memory_dir.join("existing.md"), "keep existing").unwrap();
    let executor = FakeExecutor {
        calls: Arc::new(AtomicUsize::new(0)),
        outcome: FakeOutcome::PartialWriteAndFail,
    };
    let result = workspace
        .run_turn_end(
            request(
                &dir,
                &memory_dir_text,
                vec![msg("u1", MessageRole::User, "remember")],
            ),
            &executor,
        )
        .await;
    assert!(result.is_err());
    assert!(!memory_dir.join("partial_topic.md").exists());
    assert!(!memory_dir.join("nested/new_topic.md").exists());
    assert!(!memory_dir.join("nested").exists());
    assert_eq!(
        fs::read_to_string(memory_dir.join("MEMORY.md")).unwrap(),
        "- [Old](old.md)\n"
    );
    assert_eq!(
        fs::read_to_string(memory_dir.join("old.md")).unwrap(),
        "old body"
    );
    assert_eq!(
        fs::read_to_string(memory_dir.join("existing.md")).unwrap(),
        "keep existing"
    );
    assert_eq!(workspace.covered_range("s1").cursor_uuid, None);
    assert!(events.writes.lock().unwrap().is_empty());
    assert!(messages.messages.lock().unwrap().is_empty());
}

#[tokio::test]
async fn slow_failure_uses_completion_time_for_breaker_cooldown() {
    let (temp, workspace, _events, _messages) = setup();
    let dir = temp.path().to_string_lossy().into_owned();
    let memory_dir = temp.path().join("memory");
    fs::create_dir_all(&memory_dir).unwrap();
    let memory_dir_text = memory_dir.to_string_lossy().into_owned();
    let mut config = config();
    config.idle_timeout_ms = 5_000_i64;
    config.gate.cooldown_ms = 300_i64;
    workspace.update_config(config);
    let fail_calls = Arc::new(AtomicUsize::new(0));
    let slow_failure = FakeExecutor {
        calls: Arc::clone(&fail_calls),
        outcome: FakeOutcome::DelayFail(400_u64),
    };
    for now_ms in [1_000_i64, 2_000_i64, 3_000_i64] {
        let mut failure = request(
            &dir,
            &memory_dir_text,
            vec![msg("u1", MessageRole::User, "remember")],
        );
        failure.now_ms = now_ms;
        assert!(
            workspace
                .run_turn_end(failure, &slow_failure)
                .await
                .is_err()
        );
    }
    assert_eq!(fail_calls.load(Ordering::SeqCst), 3_usize);

    let retry_calls = Arc::new(AtomicUsize::new(0));
    let retry_executor = FakeExecutor {
        calls: Arc::clone(&retry_calls),
        outcome: FakeOutcome::Empty,
    };
    let mut second = request(
        &dir,
        &memory_dir_text,
        vec![msg("u1", MessageRole::User, "remember")],
    );
    second.now_ms = 3_000_i64 + 400_i64 + 20_i64;
    let outcome = workspace
        .run_turn_end(second, &retry_executor)
        .await
        .unwrap();
    assert_eq!(outcome.gate.decision, GateDecision::Skip);
    assert_eq!(outcome.gate.reason, GateReason::CircuitBreaker);
    assert_eq!(retry_calls.load(Ordering::SeqCst), 0_usize);
}
