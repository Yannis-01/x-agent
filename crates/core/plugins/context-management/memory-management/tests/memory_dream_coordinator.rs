use std::{
    fs,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};

use codeagent_plugin_memory_management::memory_dream::{
    DreamConfig, DreamEventEmitter, DreamExecutionOutcome, DreamExecutor, DreamGateReason,
    DreamRequest, DreamScheduleConfig, MemoryDream, ProcessProbe,
};
use context_management_contracts::BoxFuture;
use context_management_contracts::memory::MemoryError;
use core_wire::events::dream::{
    EventDreamAbortedProperties, EventDreamCompletedProperties, EventDreamFailedProperties,
    EventDreamProgressProperties, EventDreamStartedProperties,
};

struct FakeProbe(bool);

impl ProcessProbe for FakeProbe {
    fn is_alive(&self, _: u32) -> bool {
        self.0
    }
}

#[derive(Default)]
struct RecordingEmitter {
    writes: Arc<Mutex<Vec<(String, String)>>>,
    started: Arc<Mutex<Vec<EventDreamStartedProperties>>>,
    progress: Arc<Mutex<Vec<EventDreamProgressProperties>>>,
    completed: Arc<Mutex<Vec<EventDreamCompletedProperties>>>,
    failed: Arc<Mutex<Vec<EventDreamFailedProperties>>>,
    aborted: Arc<Mutex<Vec<EventDreamAbortedProperties>>>,
}

impl DreamEventEmitter for RecordingEmitter {
    fn emit_write(&self, memory_dir: &str, filename: &str, _: &str) {
        self.writes
            .lock()
            .unwrap()
            .push((memory_dir.to_owned(), filename.to_owned()));
    }
    fn emit_started(&self, properties: EventDreamStartedProperties) {
        self.started.lock().unwrap().push(properties);
    }
    fn emit_progress(&self, properties: EventDreamProgressProperties) {
        self.progress.lock().unwrap().push(properties);
    }
    fn emit_completed(&self, properties: EventDreamCompletedProperties) {
        self.completed.lock().unwrap().push(properties);
    }
    fn emit_failed(&self, properties: EventDreamFailedProperties) {
        self.failed.lock().unwrap().push(properties);
    }
    fn emit_aborted(&self, properties: EventDreamAbortedProperties) {
        self.aborted.lock().unwrap().push(properties);
    }
}

struct FakeExecutor {
    fail: bool,
    delay_ms: u64,
}

impl DreamExecutor for FakeExecutor {
    fn consolidate<'a>(
        &'a self,
        request: DreamRequest,
    ) -> BoxFuture<'a, Result<DreamExecutionOutcome, MemoryError>> {
        let fail = self.fail;
        let delay = self.delay_ms;
        Box::pin(async move {
            if delay > 0_u64 {
                tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
            }
            if fail {
                return Err(MemoryError::Internal("api_key=secret failure".into()));
            }
            let topic = std::path::Path::new(&request.memory_dir).join("experience_new.md");
            fs::write(
                &topic,
                "---\ntype: experience\ntitle: New\ndescription: new\ncategory: debugging\nnature: pitfall\ntier: B\nqualityScore: 70\n---\nbody",
            )
            .unwrap();
            Ok(DreamExecutionOutcome {
                summary: Some("done".into()),
                turns: vec![context_management_contracts::memory::DreamTurn {
                    text: "consolidated".into(),
                    tool_use_count: 1_u32,
                }],
                tool_use_count: 1_u32,
                files_touched: vec!["experience_new.md".into()],
            })
        })
    }
}

fn config() -> DreamConfig {
    DreamConfig {
        auto_memory_enabled: true,
        auto_dream_enabled: true,
        schedule: DreamScheduleConfig {
            min_hours: 1_u32,
            min_sessions: 1_u32,
        },
        timeout_ms: 2_000_u64,
        headless: true,
        idle_timeout_ms: 500_i64,
        ..DreamConfig::default()
    }
}

fn current_ms() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

fn set_mtime(path: &std::path::Path, modified: SystemTime) {
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(modified)
        .unwrap();
}

fn request(memory_dir: &str) -> DreamRequest {
    DreamRequest {
        memory_dir: memory_dir.into(),
        session_id: "s1".into(),
        now_ms: 10_000_000_i64,
        operation_id: "op-1".into(),
        prior_mtime_ms: 0_i64,
        hours_since: 25.0_f64,
        sessions_reviewing: 2.0_f64,
        prompt: String::new(),
    }
}

#[tokio::test]
async fn success_emits_events_writes_report_rebuilds_index_and_keeps_lock() {
    let temp = tempfile::tempdir().unwrap();
    let memory_dir = temp.path().join("memory");
    fs::create_dir_all(&memory_dir).unwrap();
    fs::write(
        memory_dir.join("MEMORY.md"),
        "- [Gone](gone.md) — dangling\n",
    )
    .unwrap();
    let emitter = Arc::new(RecordingEmitter::default());
    let workspace = MemoryDream::new(config()).with_event_emitter(emitter.clone());
    let executor = FakeExecutor {
        fail: false,
        delay_ms: 0_u64,
    };
    let probe = FakeProbe(false);
    let (decision, prior) =
        workspace.prepare_schedule(&memory_dir.to_string_lossy(), 10_000_000_i64, 2_u32, &probe);
    assert!(decision.allowed);
    let mut req = request(&memory_dir.to_string_lossy());
    req.prior_mtime_ms = prior.unwrap_or(0_i64);
    let outcome = workspace.run_dream_task(req, &executor).await.unwrap();
    assert!(!outcome.report.is_empty());
    assert_eq!(emitter.started.lock().unwrap().len(), 1_usize);
    assert_eq!(emitter.progress.lock().unwrap().len(), 1_usize);
    assert_eq!(emitter.completed.lock().unwrap().len(), 1_usize);
    assert!(!emitter.writes.lock().unwrap().is_empty());
    let report_dir = memory_dir.join("dream-reports");
    assert!(fs::read_dir(report_dir).unwrap().count() >= 1_usize);
    assert!(memory_dir.join("_experienceIndex.json").exists());
    assert!(memory_dir.join("lexical-v1.json").exists());
    let index = fs::read_to_string(memory_dir.join("MEMORY.md")).unwrap();
    assert!(!index.contains("gone.md"));
    assert!(memory_dir.join(".consolidate-lock").exists());
}

#[tokio::test]
async fn failure_rolls_back_lock_redacts_error_and_emits_failed() {
    let temp = tempfile::tempdir().unwrap();
    let memory_dir = temp.path().join("memory");
    fs::create_dir_all(&memory_dir).unwrap();
    let emitter = Arc::new(RecordingEmitter::default());
    let workspace = MemoryDream::new(config()).with_event_emitter(emitter.clone());
    let executor = FakeExecutor {
        fail: true,
        delay_ms: 0_u64,
    };
    let probe = FakeProbe(false);
    let (decision, prior) =
        workspace.prepare_schedule(&memory_dir.to_string_lossy(), 10_000_000_i64, 2_u32, &probe);
    assert!(decision.allowed);
    let mut req = request(&memory_dir.to_string_lossy());
    req.prior_mtime_ms = prior.unwrap_or(0_i64);
    let result = workspace.run_dream_task(req, &executor).await;
    assert!(result.is_err());
    assert_eq!(emitter.failed.lock().unwrap().len(), 1_usize);
    let failure = &emitter.failed.lock().unwrap()[0];
    assert!(
        !failure
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("secret")
    );
    assert!(
        failure
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("[REDACTED]")
    );
    assert!(!memory_dir.join(".consolidate-lock").exists());
}

#[tokio::test]
async fn timeout_fails_and_rolls_back_lock() {
    let temp = tempfile::tempdir().unwrap();
    let memory_dir = temp.path().join("memory");
    fs::create_dir_all(&memory_dir).unwrap();
    let emitter = Arc::new(RecordingEmitter::default());
    let mut cfg = config();
    cfg.timeout_ms = 20_u64;
    let workspace = MemoryDream::new(cfg).with_event_emitter(emitter.clone());
    let executor = FakeExecutor {
        fail: false,
        delay_ms: 80_u64,
    };
    let probe = FakeProbe(false);
    let (decision, prior) =
        workspace.prepare_schedule(&memory_dir.to_string_lossy(), 10_000_000_i64, 2_u32, &probe);
    assert!(decision.allowed);
    let mut req = request(&memory_dir.to_string_lossy());
    req.prior_mtime_ms = prior.unwrap_or(0_i64);
    let result = workspace.run_dream_task(req, &executor).await;
    assert!(result.is_err());
    assert_eq!(emitter.failed.lock().unwrap().len(), 1_usize);
    assert!(!memory_dir.join(".consolidate-lock").exists());
}

#[test]
fn prepare_schedule_respects_gate_and_lock() {
    let temp = tempfile::tempdir().unwrap();
    let memory_dir = temp.path().join("memory");
    fs::create_dir_all(&memory_dir).unwrap();
    let workspace = MemoryDream::new(config());
    let probe = FakeProbe(true);
    let (decision, prior) =
        workspace.prepare_schedule(&memory_dir.to_string_lossy(), 10_000_000_i64, 2_u32, &probe);
    assert!(decision.allowed);
    assert_eq!(prior, Some(0_i64));
    let (held, _) =
        workspace.prepare_schedule(&memory_dir.to_string_lossy(), 10_000_001_i64, 2_u32, &probe);
    assert!(!held.allowed);
    let mut disabled = config();
    disabled.auto_dream_enabled = false;
    let workspace = MemoryDream::new(disabled);
    let (decision, _) =
        workspace.prepare_schedule(&memory_dir.to_string_lossy(), 10_000_000_i64, 2_u32, &probe);
    assert!(!decision.allowed);
}

#[test]
fn reclaimed_lock_does_not_hold_min_hours_gate() {
    let temp = tempfile::tempdir().unwrap();
    let memory_dir = temp.path().join("memory");
    fs::create_dir_all(&memory_dir).unwrap();
    let lock = memory_dir.join(".consolidate-lock");
    let mut cfg = config();
    cfg.schedule.min_hours = 24_u32;
    cfg.schedule.min_sessions = 5_u32;
    let workspace = MemoryDream::new(cfg);
    let now = current_ms();

    // Fresh mtime but dead/invalid PID: reclaimable and not blocked by 24h.
    fs::write(&lock, "999999").unwrap();
    let (decision, prior) =
        workspace.prepare_schedule(&memory_dir.to_string_lossy(), now, 5_u32, &FakeProbe(false));
    assert!(decision.allowed, "{decision:?}");
    assert_eq!(
        fs::read_to_string(&lock).unwrap().trim(),
        std::process::id().to_string()
    );
    assert!(prior.is_some());

    // Fresh mtime and unparseable body are also reclaimable even if the probe
    // would report any PID alive.
    fs::write(&lock, "not-a-pid").unwrap();
    let (decision, _) =
        workspace.prepare_schedule(&memory_dir.to_string_lossy(), now, 5_u32, &FakeProbe(true));
    assert!(decision.allowed, "{decision:?}");
    assert_eq!(
        fs::read_to_string(&lock).unwrap().trim(),
        std::process::id().to_string()
    );

    // A live fresh holder still blocks and its lock stays untouched.
    fs::write(&lock, "4242").unwrap();
    let before_mtime = fs::metadata(&lock).unwrap().modified().unwrap();
    let (decision, prior) =
        workspace.prepare_schedule(&memory_dir.to_string_lossy(), now, 5_u32, &FakeProbe(true));
    assert!(!decision.allowed);
    assert_eq!(decision.reason, DreamGateReason::NotEnoughHours);
    assert!(prior.is_none());
    assert_eq!(fs::read_to_string(&lock).unwrap().trim(), "4242");
    assert_eq!(
        fs::metadata(&lock).unwrap().modified().unwrap(),
        before_mtime
    );

    // Stale (>1h) live holder is reclaimable even under the 24h min-hours gate.
    set_mtime(
        &lock,
        SystemTime::now() - Duration::from_secs(2 * 3_600_u64),
    );
    let (decision, prior) =
        workspace.prepare_schedule(&memory_dir.to_string_lossy(), now, 5_u32, &FakeProbe(true));
    assert!(decision.allowed, "{decision:?}");
    assert!(prior.unwrap_or(0_i64) > 0_i64);
    assert_eq!(
        fs::read_to_string(&lock).unwrap().trim(),
        std::process::id().to_string()
    );
}

#[tokio::test]
async fn aborting_in_flight_task_rolls_back_lock_and_emits_aborted() {
    let temp = tempfile::tempdir().unwrap();
    let memory_dir = temp.path().join("memory");
    fs::create_dir_all(&memory_dir).unwrap();
    let lock = memory_dir.join(".consolidate-lock");
    let old_time = SystemTime::now() - Duration::from_secs(48 * 3_600_u64);
    fs::write(&lock, "999999").unwrap();
    set_mtime(&lock, old_time);
    let old_ms = codeagent_plugin_memory_management::memory_dream::file_mtime_ms(&lock).unwrap();

    let emitter = Arc::new(RecordingEmitter::default());
    let workspace = MemoryDream::new(config()).with_event_emitter(emitter.clone());
    let (decision, prior) = workspace.prepare_schedule(
        &memory_dir.to_string_lossy(),
        current_ms(),
        2_u32,
        &FakeProbe(false),
    );
    assert!(decision.allowed);
    let mut req = request(&memory_dir.to_string_lossy());
    req.prior_mtime_ms = prior.unwrap_or(0_i64);
    assert_eq!(req.prior_mtime_ms, old_ms);

    let executor = FakeExecutor {
        fail: false,
        delay_ms: 10_000_u64,
    };
    let task_workspace = workspace.clone();
    let handle = tokio::spawn(async move {
        let _ = task_workspace.run_dream_task(req, &executor).await;
    });
    tokio::time::sleep(Duration::from_millis(50_u64)).await;
    assert_eq!(
        workspace.task_state("op-1").unwrap().status,
        context_management_contracts::memory::DreamTaskStatus::Running
    );
    handle.abort();
    let _ = handle.await;

    assert_eq!(emitter.aborted.lock().unwrap().len(), 1_usize);
    assert!(emitter.failed.lock().unwrap().is_empty());
    assert!(emitter.completed.lock().unwrap().is_empty());
    assert_eq!(fs::read_to_string(&lock).unwrap(), "");
    let restored_ms =
        codeagent_plugin_memory_management::memory_dream::file_mtime_ms(&lock).unwrap();
    assert!(restored_ms.abs_diff(old_ms) <= 1_000_u64);
    assert!(!memory_dir.join("dream-reports").exists());
    assert!(workspace.task_state("op-1").is_none());
}
