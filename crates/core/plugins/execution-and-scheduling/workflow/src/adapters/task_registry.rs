//! 任务注册表适配器：把工作流运行登记成 `Managed` 任务，结束时结算。
//!
//! 端口只借用 [`TaskJobs`]：登记时用调用方会话作为 owner，启动闭包留空（执行在运行器
//! 自己的线程里）；运行结束由 [`RunEventSink::run_finished`] 回调 `finish`。没有会话
//! 的调用（例如离线脚本）在这里被拒绝，不会产生无主任务。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use core_contracts::SessionId;
use task_jobs_contracts::{
    JobId, JobKind, JobLaunch, JobSpec, Liveness, OutputMode, TaskJobs, Terminal, Termination,
};

use crate::workflow::runs::acceptance::{RegistrationRequest, RunEventSink, TaskRegistrar};
use crate::workflow::runs::state::RunStatus;

/// 把运行登记为后台任务的端口实现。
pub struct TaskJobsRegistrar {
    /// 任务注册表端口。
    jobs: Arc<dyn TaskJobs>,
    /// 运行标识到任务编号的映射；结算后移除。
    tasks: Mutex<HashMap<String, JobId>>,
}

impl TaskJobsRegistrar {
    /// 用注册表端口构造适配器。
    pub fn new(jobs: Arc<dyn TaskJobs>) -> Self {
        Self {
            jobs,
            tasks: Mutex::new(HashMap::new()),
        }
    }

    /// 运行状态到任务终态的映射。
    fn terminal(status: RunStatus) -> Terminal {
        match status {
            RunStatus::Completed => Terminal::Completed,
            RunStatus::Failed | RunStatus::Stopped | RunStatus::Running => Terminal::Failed,
        }
    }
}

impl TaskRegistrar for TaskJobsRegistrar {
    fn register(&self, request: &RegistrationRequest) -> Result<String, String> {
        let session = request
            .session_id
            .as_deref()
            .ok_or_else(|| "a session is required to register a workflow task".to_owned())?;
        let spec = JobSpec {
            kind: JobKind::Managed,
            label: request.name.clone(),
            owner: SessionId::new(session),
            parent_session_id: None,
            owning_turn: None,
            tool_call: None,
            attributes: serde_json::Map::new(),
            is_resume: false,
            task_id: None,
            foreground: false,
            termination: Termination::Unsupported,
            cancel: None,
            output: OutputMode::None,
            output_limit: None,
            liveness: Liveness::ActivityObserved,
        };
        let launch: JobLaunch<'_> = Box::new(|_context| Ok(()));
        let id = self
            .jobs
            .start(spec, launch)
            .map_err(|error| error.to_string())?;
        let task_id = id.to_string();
        self.tasks
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(request.run_id.clone(), id);
        Ok(task_id)
    }
}

impl RunEventSink for TaskJobsRegistrar {
    fn run_started(&self, _run_id: &str, _name: &str, _task_id: &str) {}

    fn run_finished(&self, run_id: &str, status: RunStatus, summary: Option<String>) {
        let id = self
            .tasks
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(run_id);
        if let Some(id) = id {
            self.jobs.finish(&id, Self::terminal(status), summary);
        }
    }
}
