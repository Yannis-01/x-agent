//! SDV for per-turn memory prefetch, desc-only budget, dedupe, nested memory and events.
use std::{
    fs,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use codeagent_plugin_memory_management::memory_stats::{MemoryStatsConfig, MemoryStatsStore};
use codeagent_plugin_memory_management::memory_workspace::{
    MemoryEventEmitter, MemorySettings, MemoryWorkspace, MemoryWorkspaceConfig,
};
use context_management_contracts::{
    CancellationToken, SessionId,
    memory::{
        AgentMemoryScope, FindRelevantMemoriesOptions, MemoryDeletePayload, MemoryError,
        MemoryFirstRecallPayload, MemoryIndex, MemoryIndexApi, MemoryIndexService,
        MemoryRecallPayload, MemoryStatsService, RelevantMemory,
    },
    session::{ConversationMessageExt, Message, MessageBlock},
};
use core_contracts::ToolCallId;
use tempfile::TempDir;

struct FakeIndex {
    results: Vec<RelevantMemory>,
    delay: Duration,
    calls: Arc<AtomicUsize>,
    options: Arc<Mutex<Vec<FindRelevantMemoriesOptions>>>,
}

impl MemoryIndexApi for FakeIndex {
    fn register_index(
        &self,
        _: Arc<dyn MemoryIndex>,
    ) -> Result<(), context_management_contracts::memory::MemoryError> {
        Ok(())
    }
    fn unregister_index(
        &self,
        _: &Arc<dyn MemoryIndex>,
    ) -> Result<(), context_management_contracts::memory::MemoryError> {
        Ok(())
    }
    fn find_relevant(
        &self,
        _query: &str,
        _memory_dir: &str,
        opts: &FindRelevantMemoriesOptions,
    ) -> Result<Vec<RelevantMemory>, context_management_contracts::memory::MemoryError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.options.lock().unwrap().push(opts.clone());
        if !self.delay.is_zero() {
            std::thread::sleep(self.delay);
        }
        Ok(self.results.clone())
    }
}

#[derive(Default)]
struct RecordingEmitter {
    deletes: Mutex<Vec<MemoryDeletePayload>>,
    recalls: Mutex<Vec<MemoryRecallPayload>>,
    first_recalls: Mutex<Vec<MemoryFirstRecallPayload>>,
}

impl MemoryEventEmitter for RecordingEmitter {
    fn emit_delete(&self, payload: MemoryDeletePayload) {
        self.deletes.lock().unwrap().push(payload);
    }
    fn emit_recall(&self, payload: MemoryRecallPayload) {
        self.recalls.lock().unwrap().push(payload);
    }
    fn emit_first_recall(&self, payload: MemoryFirstRecallPayload) {
        self.first_recalls.lock().unwrap().push(payload);
    }
}

fn config(auto_mem: &TempDir) -> MemoryWorkspaceConfig {
    let home = auto_mem.path().join("home");
    let base = auto_mem.path().join("base");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&base).unwrap();
    MemoryWorkspaceConfig {
        home_dir: Some(home),
        memory_base: Some(base),
        remote_memory_base: false,
        auto_memory_dir: Some(auto_mem.path().to_path_buf()),
        managed_dir: None,
        additional_directories: Vec::new(),
        additional_assets_dir: None,
        include_external: false,
        settings: MemorySettings::default(),
    }
}

fn hit(path: &std::path::Path, description: &str) -> RelevantMemory {
    RelevantMemory {
        path: path.to_string_lossy().into_owned(),
        mtime_ms: 1,
        description: description.into(),
        score_ratio: 1.0,
    }
}

fn workspace_with<I: MemoryIndexApi + 'static>(
    config: MemoryWorkspaceConfig,
    index: I,
    emitter: Arc<RecordingEmitter>,
) -> MemoryWorkspace {
    let index_service = Arc::new(MemoryIndexService::new(Box::new(index)));
    let stats_service = Arc::new(MemoryStatsService::new(Box::new(MemoryStatsStore::new(
        MemoryStatsConfig::default(),
    ))));
    MemoryWorkspace::new(config)
        .with_services(index_service, stats_service)
        .with_event_emitter(emitter)
}

fn tool_read_message(path: &std::path::Path) -> Message {
    Message::Assistant(ConversationMessageExt::new(vec![MessageBlock::ToolUse {
        id: ToolCallId::from("call-1"),
        name: "Read".into(),
        input: serde_json::json!({ "file_path": path }),
    }]))
}

/// SDV for non-blocking prefetch, desc-only format, budget, dedupe, read state,
/// nested memory and recall/first-recall events.
/// # Brief
/// Start prefetch, confirm immediate consume is empty, then consume ready attachments
/// after completion and verify all design budgets/events.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sdv_prefetch_attachments_budget_dedupe_nested_and_events() {
    let auto = tempfile::tempdir().unwrap();
    fs::create_dir_all(auto.path().join("contextfs/memories")).unwrap();
    let a = auto.path().join("a.md");
    let b = auto.path().join("b.md");
    let c = auto.path().join("c.md");
    let d = auto.path().join("d.md");
    let nested = auto.path().join("nested.md");
    fs::write(
        &a,
        "---\ntype: project\ndescription: Alpha desc\n---\nSee [Nested](nested.md)\n",
    )
    .unwrap();
    fs::write(
        &b,
        "---\ntype: project\ndescription: Beta desc\n---\nbody\n",
    )
    .unwrap();
    fs::write(
        &c,
        "---\ntype: project\ndescription: Gamma desc\n---\nbody\n",
    )
    .unwrap();
    fs::write(&d, "---\ntype: project\n---\nbody\n").unwrap();
    fs::write(
        &nested,
        "---\ntype: project\ndescription: Nested desc\n---\nnested body\n",
    )
    .unwrap();

    let calls = Arc::new(AtomicUsize::new(0));
    let options = Arc::new(Mutex::new(Vec::new()));
    let index = FakeIndex {
        results: vec![
            hit(&a, "Alpha desc"),
            hit(&b, "Beta desc"),
            hit(&c, "Gamma desc"),
            hit(&d, ""),
            hit(&a, "Alpha desc"),
        ],
        delay: Duration::from_millis(60),
        calls: Arc::clone(&calls),
        options: Arc::clone(&options),
    };
    let emitter = Arc::new(RecordingEmitter::default());
    let workspace = workspace_with(config(&auto), index, Arc::clone(&emitter));
    let session = SessionId::from("session-1");
    let directory = auto.path().to_str().unwrap();
    let messages = vec![tool_read_message(&c)];
    let started = workspace.start_relevant_memory_prefetch(
        &session,
        directory,
        "rust memory",
        &messages,
        CancellationToken::new(),
    );
    assert!(started);
    assert!(
        workspace
            .take_ready_relevant_memories(&session, &messages)
            .is_empty()
    );
    tokio::time::sleep(Duration::from_millis(120)).await;
    let attachments = workspace.take_ready_relevant_memories(&session, &messages);
    assert!(!attachments.is_empty());
    assert!(attachments.len() <= 5_usize);
    let relevant: Vec<_> = attachments
        .iter()
        .filter(|attachment| attachment.subtype == "relevant_memories")
        .collect();
    assert!(relevant.len() <= 5_usize);
    let contents: Vec<String> = relevant
        .iter()
        .filter_map(|attachment| attachment.content.as_str().map(str::to_owned))
        .collect();
    assert!(
        contents
            .iter()
            .any(|line| line.starts_with("- [Alpha desc](") && line.contains("a.md"))
    );
    assert!(
        contents
            .iter()
            .any(|line| line == &format!("- {}", d.display()))
    );
    assert!(!contents.iter().any(|line| line.contains("Gamma desc")));
    let nested_attachment = attachments
        .iter()
        .find(|attachment| attachment.subtype == "nested_memory")
        .expect("nested memory attachment");
    assert!(
        nested_attachment
            .content
            .as_str()
            .unwrap_or_default()
            .contains("Nested desc")
    );
    assert!(attachments.iter().any(|attachment| attachment.head.is_mute));

    let first_options = options.lock().unwrap().first().cloned().unwrap();
    assert!(first_options.exclude_types.contains("persistent"));
    assert!(first_options.already_surfaced.is_empty());
    assert_eq!(emitter.first_recalls.lock().unwrap().len(), 1);
    assert!(!emitter.recalls.lock().unwrap().is_empty());

    // A second session still emits first-recall only once per workspace; repeated
    // prefetch in the same session filters already surfaced paths.
    let session2 = SessionId::from("session-2");
    let messages2 = vec![tool_read_message(&c)];
    assert!(workspace.start_relevant_memory_prefetch(
        &session2,
        directory,
        "rust memory",
        &messages2,
        CancellationToken::new()
    ));
    tokio::time::sleep(Duration::from_millis(120)).await;
    let first = workspace.take_ready_relevant_memories(&session2, &messages2);
    assert!(!first.is_empty());
    assert!(workspace.start_relevant_memory_prefetch(
        &session2,
        directory,
        "rust memory",
        &messages2,
        CancellationToken::new()
    ));
    tokio::time::sleep(Duration::from_millis(120)).await;
    let second = workspace.take_ready_relevant_memories(&session2, &messages2);
    assert!(second.is_empty());
    assert_eq!(emitter.first_recalls.lock().unwrap().len(), 1);

    // Cancelled prefetch is not started.
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(!workspace.start_relevant_memory_prefetch(
        &session2,
        directory,
        "rust memory",
        &[],
        cancel
    ));
    // Short query fails the length gate.
    assert!(!workspace.start_relevant_memory_prefetch(
        &SessionId::from("session-short"),
        directory,
        "hi",
        &[],
        CancellationToken::new()
    ));
}

/// SDV for 6400-character desc-only budget and max-5 truncation.
/// # Brief
/// Six hits are capped at five; long descriptions stop at the 6400 char budget.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sdv_desc_only_char_budget_and_candidate_cap() {
    let auto = tempfile::tempdir().unwrap();
    let mut results = Vec::new();
    for index in 0..6_usize {
        let path = auto.path().join(format!("m{index}.md"));
        fs::write(&path, "---\ntype: project\ndescription: long\n---\nbody\n").unwrap();
        results.push(hit(&path, "long"));
    }
    let index = FakeIndex {
        results,
        delay: Duration::ZERO,
        calls: Arc::new(AtomicUsize::new(0)),
        options: Arc::new(Mutex::new(Vec::new())),
    };
    let emitter = Arc::new(RecordingEmitter::default());
    let workspace = workspace_with(config(&auto), index, emitter);
    let session = SessionId::from("session-cap");
    let directory = auto.path().to_str().unwrap();
    workspace.start_relevant_memory_prefetch(
        &session,
        directory,
        "rust memory",
        &[],
        CancellationToken::new(),
    );
    tokio::time::sleep(Duration::from_millis(20)).await;
    let attachments = workspace.take_ready_relevant_memories(&session, &[]);
    let relevant = attachments
        .iter()
        .filter(|attachment| attachment.subtype == "relevant_memories")
        .count();
    assert_eq!(relevant, 5);

    let budgeted = tempfile::tempdir().unwrap();
    let first = budgeted.path().join("one.md");
    let second = budgeted.path().join("two.md");
    fs::write(&first, "---\ntype: project\ndescription: one\n---\nx\n").unwrap();
    fs::write(&second, "---\ntype: project\ndescription: two\n---\nx\n").unwrap();
    let huge = "x".repeat(4000_usize);
    let index = FakeIndex {
        results: vec![hit(&first, &huge), hit(&second, &huge)],
        delay: Duration::ZERO,
        calls: Arc::new(AtomicUsize::new(0)),
        options: Arc::new(Mutex::new(Vec::new())),
    };
    let workspace = workspace_with(
        config(&budgeted),
        index,
        Arc::new(RecordingEmitter::default()),
    );
    let session = SessionId::from("session-budget");
    workspace.start_relevant_memory_prefetch(
        &session,
        budgeted.path().to_str().unwrap(),
        "rust memory",
        &[],
        CancellationToken::new(),
    );
    tokio::time::sleep(Duration::from_millis(20)).await;
    let attachments = workspace.take_ready_relevant_memories(&session, &[]);
    let relevant = attachments
        .iter()
        .filter(|attachment| attachment.subtype == "relevant_memories")
        .count();
    assert_eq!(relevant, 1);
}

/// SDV for AR-WS-RP02 deferred consumption and cancellation boundaries.
/// # Brief
/// An unsettled prefetch at TurnEnd survives finish_turn and is consumed at the
/// next collection point; explicit cancel and parent cancellation still discard it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sdv_unsettled_prefetch_survives_turn_end_and_cancellation_works() {
    let auto = tempfile::tempdir().unwrap();
    let path = auto.path().join("deferred.md");
    fs::write(
        &path,
        "---\ntype: project\ndescription: Deferred desc\n---\nbody\n",
    )
    .unwrap();
    let index = FakeIndex {
        results: vec![hit(&path, "Deferred desc")],
        delay: Duration::from_millis(80),
        calls: Arc::new(AtomicUsize::new(0)),
        options: Arc::new(Mutex::new(Vec::new())),
    };
    let emitter = Arc::new(RecordingEmitter::default());
    let workspace = workspace_with(config(&auto), index, Arc::clone(&emitter));
    let session = SessionId::from("session-deferred");
    let directory = auto.path().to_str().unwrap();
    assert!(workspace.start_relevant_memory_prefetch(
        &session,
        directory,
        "rust memory",
        &[],
        CancellationToken::new(),
    ));
    let started = Instant::now();
    let first = workspace.take_ready_relevant_memories(&session, &[]);
    assert!(first.is_empty());
    assert!(started.elapsed() < Duration::from_millis(50));
    // TurnEnd must not cancel an unsettled prefetch.
    workspace.finish_turn(&session);
    tokio::time::sleep(Duration::from_millis(150)).await;
    let next = workspace.take_ready_relevant_memories(&session, &[]);
    assert!(
        next.iter()
            .any(|attachment| attachment.subtype == "relevant_memories"),
        "deferred prefetch must be consumable on the next collection point"
    );
    assert_eq!(emitter.recalls.lock().unwrap().len(), 1);

    // Explicit cancellation discards a pending prefetch.
    let explicit = SessionId::from("session-explicit-cancel");
    let slow = tempfile::tempdir().unwrap();
    let slow_path = slow.path().join("slow.md");
    fs::write(
        &slow_path,
        "---\ntype: project\ndescription: Slow desc\n---\nbody\n",
    )
    .unwrap();
    let slow_index = FakeIndex {
        results: vec![hit(&slow_path, "Slow desc")],
        delay: Duration::from_millis(80),
        calls: Arc::new(AtomicUsize::new(0)),
        options: Arc::new(Mutex::new(Vec::new())),
    };
    let slow_workspace = workspace_with(
        config(&slow),
        slow_index,
        Arc::new(RecordingEmitter::default()),
    );
    let slow_directory = slow.path().to_str().unwrap();
    assert!(slow_workspace.start_relevant_memory_prefetch(
        &explicit,
        slow_directory,
        "rust memory",
        &[],
        CancellationToken::new(),
    ));
    slow_workspace.cancel_pending_prefetch(&explicit);
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(
        slow_workspace
            .take_ready_relevant_memories(&explicit, &[])
            .is_empty()
    );

    // Cancelling the turn-level token after start also prevents delivery.
    let parent_cancel = SessionId::from("session-parent-cancel");
    let cancellation = CancellationToken::new();
    assert!(slow_workspace.start_relevant_memory_prefetch(
        &parent_cancel,
        slow_directory,
        "rust memory",
        &[],
        cancellation.clone(),
    ));
    cancellation.cancel();
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(
        slow_workspace
            .take_ready_relevant_memories(&parent_cancel, &[])
            .is_empty()
    );
}

struct ScopedIndex {
    agent_hit: RelevantMemory,
    auto_hit: RelevantMemory,
    empty_agent_dir: String,
    seen: Arc<Mutex<Vec<String>>>,
}

impl MemoryIndexApi for ScopedIndex {
    fn register_index(&self, _: Arc<dyn MemoryIndex>) -> Result<(), MemoryError> {
        Ok(())
    }
    fn unregister_index(&self, _: &Arc<dyn MemoryIndex>) -> Result<(), MemoryError> {
        Ok(())
    }
    fn find_relevant(
        &self,
        _query: &str,
        memory_dir: &str,
        _opts: &FindRelevantMemoriesOptions,
    ) -> Result<Vec<RelevantMemory>, MemoryError> {
        self.seen.lock().unwrap().push(memory_dir.to_owned());
        if memory_dir.contains(&self.empty_agent_dir) {
            return Ok(Vec::new());
        }
        if memory_dir.contains("agent-memory") {
            return Ok(vec![self.agent_hit.clone()]);
        }
        Ok(vec![self.auto_hit.clone()])
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_memory_recall_is_isolated_and_falls_back_to_auto_memory() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let base = root.path().join("base");
    let auto = root.path().join("auto-memory");
    let project = root.path().join("project");
    for directory in [&home, &base, &auto, &project] {
        fs::create_dir_all(directory).unwrap();
    }
    let agent_dir = base.join("agent-memory").join("agent-a");
    let miss_dir = base.join("agent-memory").join("agent-miss");
    fs::create_dir_all(&agent_dir).unwrap();
    fs::create_dir_all(&miss_dir).unwrap();
    let agent_file = agent_dir.join("agent.md");
    let auto_file = auto.join("auto.md");
    fs::write(&agent_file, "---\ndescription: agent fact\n---\nbody\n").unwrap();
    fs::write(&auto_file, "---\ndescription: auto fact\n---\nbody\n").unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let index = ScopedIndex {
        agent_hit: hit(&agent_file, "agent fact"),
        auto_hit: hit(&auto_file, "auto fact"),
        empty_agent_dir: "agent-miss".to_owned(),
        seen: Arc::clone(&seen),
    };
    let config = MemoryWorkspaceConfig {
        home_dir: Some(home),
        memory_base: Some(base),
        remote_memory_base: false,
        auto_memory_dir: Some(auto),
        managed_dir: None,
        additional_directories: Vec::new(),
        additional_assets_dir: None,
        include_external: false,
        settings: MemorySettings::default(),
    };
    let emitter = Arc::new(RecordingEmitter::default());
    let workspace = workspace_with(config, index, emitter);
    let directory = project.to_string_lossy().into_owned();
    let session = SessionId::from("session-agent");
    workspace.record_agent_memory(&session, "agent-a", AgentMemoryScope::User);
    assert!(workspace.start_relevant_memory_prefetch(
        &session,
        &directory,
        "QUOKKA_AGENT_ONLY",
        &[],
        CancellationToken::new(),
    ));
    tokio::time::sleep(Duration::from_millis(40)).await;
    let attachments = workspace.take_ready_relevant_memories(&session, &[]);
    assert!(attachments.iter().any(|attachment| {
        attachment
            .content
            .as_str()
            .unwrap_or_default()
            .contains("agent.md")
    }));
    assert!(!attachments.iter().any(|attachment| {
        attachment
            .content
            .as_str()
            .unwrap_or_default()
            .contains("auto.md")
    }));
    {
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1_usize);
        assert!(seen[0].contains("agent-a"));
    }

    // A missing agent memory directory falls back directly to auto memory.
    let absent_session = SessionId::from("session-agent-absent");
    workspace.record_agent_memory(&absent_session, "agent-absent", AgentMemoryScope::User);
    assert!(workspace.start_relevant_memory_prefetch(
        &absent_session,
        &directory,
        "QUOKKA_AUTO_ONLY",
        &[],
        CancellationToken::new(),
    ));
    tokio::time::sleep(Duration::from_millis(40)).await;
    let attachments = workspace.take_ready_relevant_memories(&absent_session, &[]);
    assert!(attachments.iter().any(|attachment| {
        attachment
            .content
            .as_str()
            .unwrap_or_default()
            .contains("auto.md")
    }));

    // An existing agent directory with no hits falls back to auto memory.
    let miss_session = SessionId::from("session-agent-miss");
    workspace.record_agent_memory(&miss_session, "agent-miss", AgentMemoryScope::User);
    assert!(workspace.start_relevant_memory_prefetch(
        &miss_session,
        &directory,
        "QUOKKA_AUTO_ONLY",
        &[],
        CancellationToken::new(),
    ));
    tokio::time::sleep(Duration::from_millis(40)).await;
    let attachments = workspace.take_ready_relevant_memories(&miss_session, &[]);
    assert!(attachments.iter().any(|attachment| {
        attachment
            .content
            .as_str()
            .unwrap_or_default()
            .contains("auto.md")
    }));
    let seen = seen.lock().unwrap();
    assert!(seen.iter().any(|dir| dir.contains("agent-miss")));
    assert!(seen.iter().any(|dir| dir.ends_with("auto-memory")));
}
