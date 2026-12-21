//! 任务注册表适配器的集成测试：会话校验、登记形状与终态结算。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use codeagent_plugin_execution_plans::workflow::adapters::task_registry::TaskJobsRegistrar;
use codeagent_plugin_execution_plans::workflow::execution::sandbox::{
    AgentDispatcher, AgentRequest,
};
use codeagent_plugin_execution_plans::workflow::runs::acceptance::{
    AcceptanceInput, RegistrationRequest, RunEventSink, TaskRegistrar,
};
use codeagent_plugin_execution_plans::workflow::runs::runner::run;
use codeagent_plugin_execution_plans::workflow::runs::state::RunStatus;
use core_contracts::SessionId;
use serde_json::Value;
use task_jobs_contracts::{
    JobId, JobLaunch, JobSpec, JobsError, ProgressReport, ReadOptions, ReadResult, StopCause,
    StopResult, TaskJobs, Terminal,
};

const SCRIPT: &str = "export const meta = { name: 'demo', description: '演示', phases: [{ title: '执行' }] }\nconst value = await agent('a')\nreturn value";

/// 内存注册表：记录登记与结算，不启动任何执行。
struct FakeJobs {
    specs: Mutex<Vec<JobSpec>>,
    finished: Mutex<Vec<(JobId, Terminal, Option<String>)>>,
    next: AtomicUsize,
}

impl FakeJobs {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            specs: Mutex::new(Vec::new()),
            finished: Mutex::new(Vec::new()),
            next: AtomicUsize::new(0),
        })
    }
}

impl TaskJobs for FakeJobs {
    fn start(&self, spec: JobSpec, _launch: JobLaunch<'_>) -> Result<JobId, JobsError> {
        self.specs.lock().unwrap().push(spec);
        let index = self.next.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(JobId::new(format!("wf_{index}")))
    }

    fn promote(&self, id: &JobId) -> Result<(), JobsError> {
        Err(JobsError::UnsupportedType(id.clone()))
    }

    fn append(&self, id: &JobId, _chunk: &[u8]) -> Result<u64, JobsError> {
        Err(JobsError::UnsupportedType(id.clone()))
    }

    fn report_progress(&self, _id: &JobId, _progress: ProgressReport) {}

    fn finish(&self, id: &JobId, status: Terminal, summary: Option<String>) {
        self.finished
            .lock()
            .unwrap()
            .push((id.clone(), status, summary));
    }

    fn acknowledge(&self, _id: &JobId) -> bool {
        false
    }

    fn read(&self, id: &JobId, _options: ReadOptions) -> Result<ReadResult, JobsError> {
        Err(JobsError::NotFound(id.clone()))
    }

    fn stop(&self, id: &JobId, _cause: StopCause) -> Result<StopResult, JobsError> {
        Err(JobsError::UnsupportedType(id.clone()))
    }

    fn list(&self, _owner: &SessionId) -> Vec<task_jobs_contracts::JobView> {
        Vec::new()
    }

    fn list_all(&self) -> Vec<task_jobs_contracts::JobView> {
        Vec::new()
    }

    fn get(&self, _id: &JobId) -> Option<task_jobs_contracts::JobView> {
        None
    }

    fn cleanup_session(&self, _owner: &SessionId) {}
}

struct FakeDispatcher;

impl AgentDispatcher for FakeDispatcher {
    fn dispatch(&self, request: AgentRequest) -> Result<Value, String> {
        Ok(Value::String(request.prompt))
    }
}

fn request(session: Option<&str>) -> RegistrationRequest {
    RegistrationRequest {
        run_id: "run-1".to_owned(),
        name: "demo".to_owned(),
        description: "demo run".to_owned(),
        session_id: session.map(str::to_owned),
    }
}

#[test]
fn registration_requires_a_session() {
    let jobs = FakeJobs::new();
    let registrar = TaskJobsRegistrar::new(jobs.clone());
    let error = registrar.register(&request(None)).expect_err("no session");
    assert!(error.contains("session"));
    assert!(jobs.specs.lock().unwrap().is_empty());
}

#[test]
fn registers_a_managed_task_for_the_caller_session() {
    let jobs = FakeJobs::new();
    let registrar = TaskJobsRegistrar::new(jobs.clone());
    let task_id = registrar.register(&request(Some("s-1"))).expect("register");
    assert_eq!(task_id, "wf_1");
    let specs = jobs.specs.lock().unwrap();
    assert_eq!(specs[0].kind, task_jobs_contracts::JobKind::Managed);
    assert_eq!(specs[0].owner, SessionId::new("s-1"));
    assert_eq!(specs[0].label, "demo");
}

#[test]
fn finish_maps_the_run_status_to_a_terminal() {
    let jobs = FakeJobs::new();
    let registrar = Arc::new(TaskJobsRegistrar::new(jobs.clone()));
    registrar.register(&request(Some("s-1"))).expect("register");
    registrar.run_finished("run-1", RunStatus::Completed, Some("done".to_owned()));
    let finished = jobs.finished.lock().unwrap();
    assert_eq!(finished.len(), 1);
    assert_eq!(finished[0].0, JobId::new("wf_1"));
    assert_eq!(finished[0].1, Terminal::Completed);
    assert_eq!(finished[0].2.as_deref(), Some("done"));
}

#[test]
fn failure_finishes_as_failed() {
    let jobs = FakeJobs::new();
    let registrar = Arc::new(TaskJobsRegistrar::new(jobs.clone()));
    registrar.register(&request(Some("s-1"))).expect("register");
    registrar.run_finished("run-1", RunStatus::Failed, Some("boom".to_owned()));
    let finished = jobs.finished.lock().unwrap();
    assert_eq!(finished[0].1, Terminal::Failed);
}

#[test]
fn unknown_runs_do_not_finish_anything() {
    let jobs = FakeJobs::new();
    let registrar = Arc::new(TaskJobsRegistrar::new(jobs.clone()));
    registrar.run_finished("missing", RunStatus::Completed, None);
    assert!(jobs.finished.lock().unwrap().is_empty());
}

#[test]
fn a_full_run_registers_and_finishes_the_task() {
    let jobs = FakeJobs::new();
    let registrar = Arc::new(TaskJobsRegistrar::new(jobs.clone()));
    let dir = std::env::temp_dir().join(format!("codeagent-wf-tasks-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let input = AcceptanceInput {
        run_id: "run-1",
        name: "demo",
        description: "demo run",
        source: SCRIPT,
        directory: &dir,
        now_ms: 1,
        session_id: Some("s-1"),
    };
    run(
        input,
        registrar.as_ref(),
        registrar.as_ref(),
        Arc::new(FakeDispatcher),
    )
    .expect("run completes");
    let finished = jobs.finished.lock().unwrap();
    assert_eq!(finished.len(), 1);
    assert_eq!(finished[0].1, Terminal::Completed);
    let _ = std::fs::remove_dir_all(&dir);
}
