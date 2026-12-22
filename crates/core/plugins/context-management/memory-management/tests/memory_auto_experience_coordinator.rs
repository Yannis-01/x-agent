use std::{
    fs,
    sync::{Arc, Mutex},
};

use codeagent_plugin_memory_management::memory_auto_experience::{
    AutoExperienceConfig, ExperienceExecutor, ExperienceExtractionOutcome,
    ExperienceExtractionRequest, ExperienceIndexMaintainer, ExperienceRunRequest,
    ExperienceSystemMessageEmitter, MemoryAutoExperience, MemoryWriteEmitter,
};
use context_management_contracts::memory::{
    ExperienceExtractionState, MemoryDeletePayload, MemoryError, MemoryTranscriptMessage,
    MemoryWritePayload, MessageRole, PendingContext,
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

impl MemoryWriteEmitter for RecordingEvents {
    fn emit_write(&self, payload: MemoryWritePayload) {
        self.writes.lock().unwrap().push(payload);
    }
    fn emit_delete(&self, _: MemoryDeletePayload) {}
}

#[derive(Default)]
struct RecordingMessages {
    messages: Arc<Mutex<Vec<(String, String, String)>>>,
}

impl ExperienceSystemMessageEmitter for RecordingMessages {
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

#[derive(Default)]
struct RecordingMaintainer {
    calls: Arc<Mutex<Vec<String>>>,
}

impl ExperienceIndexMaintainer for RecordingMaintainer {
    fn rebuild(&self, memory_dir: &str) -> Result<(), MemoryError> {
        self.calls.lock().unwrap().push(memory_dir.to_owned());
        Ok(())
    }
}

struct FakeExecutor {
    outcome: Result<ExperienceExtractionOutcome, String>,
    write_file: Option<String>,
    calls: Arc<Mutex<u32>>,
    delay_ms: u64,
}

impl ExperienceExecutor for FakeExecutor {
    fn extract<'a>(
        &'a self,
        _: ExperienceExtractionRequest,
    ) -> BoxFuture<'a, Result<ExperienceExtractionOutcome, MemoryError>> {
        let outcome = self.outcome.clone().map_err(MemoryError::Internal);
        let write_file = self.write_file.clone();
        let calls = Arc::clone(&self.calls);
        let delay_ms = self.delay_ms;
        Box::pin(async move {
            *calls.lock().unwrap() += 1_u32;
            if delay_ms > 0_u64 {
                tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
            }
            let value = outcome?;
            if let Some(file) = write_file {
                fs::write(&file, "---\ntype: experience\ntitle: Cache fix\n---\nbody").unwrap();
            }
            Ok(value)
        })
    }
}

fn request(dir: &str, memory_dir: &str) -> ExperienceRunRequest {
    ExperienceRunRequest {
        session_id: "s1".into(),
        directory: dir.into(),
        memory_dir: memory_dir.into(),
        messages: vec![msg("u1", MessageRole::User, "构建报错，修复了缓存")],
        now_ms: 1_000_i64,
        is_subagent: false,
        signal: CancellationToken::new(),
    }
}

fn config() -> AutoExperienceConfig {
    AutoExperienceConfig {
        idle_timeout_ms: 200_i64,
        headless: true,
        ..AutoExperienceConfig::default()
    }
}

#[tokio::test]
async fn success_writes_events_rebuilds_index_cleans_pointers_and_notifies() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().to_string_lossy().into_owned();
    let memory_dir = temp.path().join("memory");
    fs::create_dir_all(&memory_dir).unwrap();
    fs::write(
        memory_dir.join("MEMORY.md"),
        "- [Gone](gone.md) — dangling\n",
    )
    .unwrap();
    let file = memory_dir.join("experience_debugging_cache.md");
    let events = Arc::new(RecordingEvents::default());
    let messages = Arc::new(RecordingMessages::default());
    let maintainer = Arc::new(RecordingMaintainer::default());
    let workspace = MemoryAutoExperience::new(config())
        .with_event_emitter(events.clone())
        .with_message_emitter(messages.clone())
        .with_maintainer(maintainer.clone());
    let calls = Arc::new(Mutex::new(0_u32));
    let executor = FakeExecutor {
        outcome: Ok(ExperienceExtractionOutcome {
            written_files: vec!["experience_debugging_cache.md".into()],
            summary: Some("done".into()),
        }),
        write_file: Some(file.to_string_lossy().into_owned()),
        calls: Arc::clone(&calls),
        delay_ms: 0_u64,
    };
    let outcome = workspace
        .run_extraction(request(&dir, &memory_dir.to_string_lossy()), &executor)
        .await
        .unwrap();
    assert!(outcome.extracted);
    assert_eq!(outcome.written_files, vec!["experience_debugging_cache.md"]);
    let writes = events.writes.lock().unwrap();
    assert_eq!(writes.len(), 1_usize);
    assert_eq!(writes[0].memory_type, "experience");
    assert_eq!(maintainer.calls.lock().unwrap().len(), 1_usize);
    let saved = messages.messages.lock().unwrap();
    assert_eq!(saved.len(), 1_usize);
    assert_eq!(saved[0].1, "experience_saved");
    let index = fs::read_to_string(memory_dir.join("MEMORY.md")).unwrap();
    assert!(!index.contains("gone.md"));
    assert_eq!(*calls.lock().unwrap(), 1_u32);
}

#[tokio::test]
async fn failure_is_isolated_and_resets_state() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().to_string_lossy().into_owned();
    let memory_dir = temp.path().join("memory").to_string_lossy().into_owned();
    let workspace = MemoryAutoExperience::new(config());
    let calls = Arc::new(Mutex::new(0_u32));
    let executor = FakeExecutor {
        outcome: Err("fork failed".into()),
        write_file: None,
        calls: Arc::clone(&calls),
        delay_ms: 0_u64,
    };
    let result = workspace
        .run_extraction(request(&dir, &memory_dir), &executor)
        .await;
    assert!(result.is_err());
    assert!(!workspace.state_snapshot("s1").in_progress);
    *calls.lock().unwrap() = 0_u32;
}

#[tokio::test]
async fn disabled_gate_and_subagent_do_not_run() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().to_string_lossy().into_owned();
    let memory_dir = temp.path().join("memory").to_string_lossy().into_owned();
    let mut cfg = config();
    cfg.experience_enabled = false;
    let workspace = MemoryAutoExperience::new(cfg);
    let calls = Arc::new(Mutex::new(0_u32));
    let executor = FakeExecutor {
        outcome: Ok(ExperienceExtractionOutcome::default()),
        write_file: None,
        calls: Arc::clone(&calls),
        delay_ms: 0_u64,
    };
    let outcome = workspace
        .run_extraction(request(&dir, &memory_dir), &executor)
        .await
        .unwrap();
    assert!(!outcome.extracted);
    assert_eq!(*calls.lock().unwrap(), 0_u32);

    let workspace = MemoryAutoExperience::new(config());
    let mut subagent = request(&dir, &memory_dir);
    subagent.is_subagent = true;
    let outcome = workspace.run_extraction(subagent, &executor).await.unwrap();
    assert!(!outcome.extracted);
    assert_eq!(*calls.lock().unwrap(), 0_u32);
}

#[tokio::test]
async fn coalescing_and_trailing_limits_follow_state_machine() {
    use codeagent_plugin_memory_management::memory_auto_experience::{
        begin_or_coalesce, finish_and_next,
    };
    let pending = PendingContext {
        session_id: "s1".into(),
        memory_dir: "/tmp/m".into(),
        directory: "/tmp/d".into(),
        messages: vec![msg("u2", MessageRole::User, "second")],
        reason: "turn_end".into(),
        queued_at_ms: 2_i64,
    };
    let mut state = ExperienceExtractionState::default();
    assert!(begin_or_coalesce(&mut state, pending.clone()));
    assert!(state.in_progress);
    let coalesced = PendingContext {
        messages: vec![msg("u3", MessageRole::User, "third")],
        ..pending.clone()
    };
    assert!(!begin_or_coalesce(&mut state, coalesced));
    assert_eq!(state.pending_context.as_ref().unwrap().messages[0].id, "u3");
    let next = finish_and_next(&mut state, 2_u32);
    assert!(next.is_some());
    assert_eq!(state.trailing_run_count, 1_u32);
    assert!(state.in_progress);
    assert!(!begin_or_coalesce(&mut state, pending.clone()));
    let _ = finish_and_next(&mut state, 2_u32);
    assert_eq!(state.trailing_run_count, 2_u32);
    assert!(!begin_or_coalesce(&mut state, pending.clone()));
    let dropped = finish_and_next(&mut state, 2_u32);
    assert!(dropped.is_none());
    assert!(!state.in_progress);
    assert!(state.pending_context.is_none());
}

#[tokio::test]
async fn idle_timeout_and_written_path_filter() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().to_string_lossy().into_owned();
    let memory_dir = temp.path().join("memory").to_string_lossy().into_owned();
    let workspace = MemoryAutoExperience::new(AutoExperienceConfig {
        idle_timeout_ms: 20_i64,
        headless: true,
        ..AutoExperienceConfig::default()
    });
    let calls = Arc::new(Mutex::new(0_u32));
    let executor = FakeExecutor {
        outcome: Ok(ExperienceExtractionOutcome {
            written_files: vec!["../escape.md".into(), "MEMORY.md".into()],
            summary: None,
        }),
        write_file: None,
        calls,
        delay_ms: 80_u64,
    };
    let result = workspace
        .run_extraction(request(&dir, &memory_dir), &executor)
        .await;
    assert!(result.is_err());
    assert!(!workspace.state_snapshot("s1").in_progress);
}

#[tokio::test]
async fn extra_new_experience_files_are_discarded_without_touching_existing_ones() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().to_string_lossy().into_owned();
    let memory_dir = temp.path().join("memory");
    fs::create_dir_all(&memory_dir).unwrap();
    fs::write(memory_dir.join("experience_existing.md"), "existing").unwrap();
    let events = Arc::new(RecordingEvents::default());
    let messages = Arc::new(RecordingMessages::default());
    let workspace = MemoryAutoExperience::new(config())
        .with_event_emitter(events.clone())
        .with_message_emitter(messages.clone());
    let file_a = memory_dir.join("experience_a.md");
    let file_b = memory_dir.join("experience_b.md");
    struct WriteFiles {
        a: std::path::PathBuf,
        b: std::path::PathBuf,
    }
    impl ExperienceExecutor for WriteFiles {
        fn extract<'a>(
            &'a self,
            _: ExperienceExtractionRequest,
        ) -> BoxFuture<'a, Result<ExperienceExtractionOutcome, MemoryError>> {
            let a = self.a.clone();
            let b = self.b.clone();
            Box::pin(async move {
                fs::write(&a, "a").unwrap();
                fs::write(&b, "b").unwrap();
                fs::write(
                    a.parent().unwrap().join("MEMORY.md"),
                    "- [A](experience_a.md) — a\n- [B](experience_b.md) — b\n",
                )
                .unwrap();
                Ok(ExperienceExtractionOutcome {
                    written_files: vec!["experience_a.md".into(), "experience_b.md".into()],
                    summary: None,
                })
            })
        }
    }
    let outcome = workspace
        .run_extraction(
            request(&dir, &memory_dir.to_string_lossy()),
            &WriteFiles {
                a: file_a,
                b: file_b,
            },
        )
        .await
        .unwrap();
    assert_eq!(outcome.written_files, vec!["experience_a.md"]);
    assert!(memory_dir.join("experience_a.md").exists());
    assert!(!memory_dir.join("experience_b.md").exists());
    assert!(memory_dir.join("experience_existing.md").exists());
    assert_eq!(events.writes.lock().unwrap().len(), 1_usize);
    assert_eq!(messages.messages.lock().unwrap().len(), 1_usize);
    let saved = messages.messages.lock().unwrap()[0].2.clone();
    assert!(saved.contains("experience_a.md"));
    assert!(!saved.contains("experience_b.md"));
    let index = fs::read_to_string(memory_dir.join("MEMORY.md")).unwrap();
    assert!(index.contains("experience_a.md"));
    assert!(!index.contains("experience_b.md"));
}
