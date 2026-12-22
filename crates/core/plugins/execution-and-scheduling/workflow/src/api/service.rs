//! Workflow 服务：件装配方使用的门面，读模板/运行、跑一次运行、执行控制动作。
//!
//! 服务持有产物目录、发现根与四个端口（任务登记、运行事件、子代理派发、嵌套子运行），
//! 不直接接触 Cordis；真实接线由装配方把端口接到服务槽后构造本服务。

use std::sync::Arc;

use std::path::{Path, PathBuf};

use serde_json::Value;

use workflow_contracts::{DiscoveryRoot, WorkflowScript, WorkflowSource};

use crate::workflow::api::views::{self, RunDetail, RunSummary, TemplateView};
use crate::workflow::discovery::discover;
use crate::workflow::execution::admission::Quota;
use crate::workflow::execution::sandbox::{
    AgentDispatcher, CallerIdentity, ExecutionConfig, SubWorkflowRunner,
};
use crate::workflow::runs::acceptance::{AcceptedRun, Rejection, RunEventSink, TaskRegistrar};
use crate::workflow::runs::control::{ControlAction, ControlOutcome};
use crate::workflow::runs::journal;
use crate::workflow::runs::runner::{CompletedRun, RunError, run_with_config};
use crate::workflow::runs::snapshot;
use crate::workflow::runs::state::{RunState, RunStatus};

/// 服务调用失败的原因。
#[derive(Debug)]
pub enum ServiceError {
    /// 服务没有找到该名称或该运行。
    NotFound(String),
    /// 受理被拒：脚本不合规或任务登记失败。
    Rejected(Rejection),
    /// 运行失败。
    Run(RunError),
    /// 控制动作被状态机拒绝。
    Control(String),
    /// 读写产物失败。
    Io(String),
}

impl std::fmt::Display for ServiceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(what) => write!(formatter, "{what} was not found"),
            Self::Rejected(rejection) => write!(formatter, "{rejection}"),
            Self::Run(error) => write!(formatter, "{error}"),
            Self::Control(detail) => write!(formatter, "control action rejected: {detail}"),
            Self::Io(detail) => write!(formatter, "workflow storage failed: {detail}"),
        }
    }
}

impl std::error::Error for ServiceError {}

impl From<RunError> for ServiceError {
    fn from(error: RunError) -> Self {
        Self::Run(error)
    }
}

/// Workflow 门面。
#[derive(Clone)]
pub struct WorkflowService {
    /// 运行产物根目录；每个运行一个子目录。
    directory: PathBuf,
    /// 脚本发现根，按低到高优先级排列。
    roots: Vec<DiscoveryRoot>,
    /// 运行任务登记端口。
    registrar: Arc<dyn TaskRegistrar>,
    /// 运行事件端口。
    sink: Arc<dyn RunEventSink>,
    /// 子代理派发端口。
    dispatcher: Arc<dyn AgentDispatcher>,
    /// 运行级配额。
    quota: Quota,
    /// 嵌套子运行端口。
    sub_workflows: Option<Arc<dyn SubWorkflowRunner>>,
}

impl WorkflowService {
    /// 用产物目录、发现根与端口构造服务。
    pub fn new(
        directory: impl Into<PathBuf>,
        roots: Vec<DiscoveryRoot>,
        registrar: Arc<dyn TaskRegistrar>,
        sink: Arc<dyn RunEventSink>,
        dispatcher: Arc<dyn AgentDispatcher>,
        quota: Quota,
        sub_workflows: Option<Arc<dyn SubWorkflowRunner>>,
    ) -> Self {
        let directory = directory.into();
        let mut roots = roots;
        if let Some(directory) = crate::workflow::builtin::materialize() {
            roots.insert(0, DiscoveryRoot::new(WorkflowSource::Bundled, directory));
        }
        let sub_workflows = sub_workflows.or_else(|| {
            Some(Arc::new(
                crate::workflow::execution::nested::FileSubWorkflowRunner::new(
                    Arc::clone(&dispatcher),
                    roots.iter().map(|root| root.directory.clone()).collect(),
                    quota,
                ),
            ) as Arc<dyn SubWorkflowRunner>)
        });
        Self {
            directory,
            roots,
            registrar,
            sink,
            dispatcher,
            quota,
            sub_workflows,
        }
    }

    /// 产物根目录。
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// `scriptPath` 是否落在允许的产物目录内。
    ///
    /// 只允许运行目录下的 `scripts/` 与 `subagents/workflows/`：项目里的源脚本必须走
    /// `name`（发现）或 `script`（内联），不能直接当 `scriptPath` 传入。
    pub fn allows_script_path(&self, path: &Path) -> bool {
        let scripts = self.directory.join("scripts");
        let subagents = self
            .directory
            .parent()
            .map(|storage| storage.join("subagents").join("workflows"))
            .unwrap_or_else(|| self.directory.join("subagents"));
        path.starts_with(&scripts) || path.starts_with(&subagents)
    }

    /// 可用模板。
    pub fn templates(&self) -> Vec<TemplateView> {
        views::templates(&discover(&self.roots))
    }

    /// 历史运行，按受理时刻倒序。
    pub fn runs(&self) -> Result<Vec<RunSummary>, ServiceError> {
        views::list_runs(&self.directory).map_err(io)
    }

    /// 一次运行的详情。
    pub fn detail(&self, run_id: &str) -> Result<RunDetail, ServiceError> {
        views::detail(&self.directory, run_id).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                ServiceError::NotFound(format!("run {run_id}"))
            } else {
                io(error)
            }
        })
    }

    /// 按名称跑一个已发现的脚本。
    pub fn run_named(&self, name: &str, now_ms: u64) -> Result<CompletedRun, ServiceError> {
        self.run_named_with_args(name, "null", now_ms)
    }

    /// 按名称跑一个已发现的脚本，并把 `args` 只读注入脚本。
    pub fn run_named_with_args(
        &self,
        name: &str,
        args_json: &str,
        now_ms: u64,
    ) -> Result<CompletedRun, ServiceError> {
        self.run_named_with_caller(name, args_json, None, now_ms)
    }

    /// 按名称跑一个已发现的脚本，并带上调用方身份。
    pub fn run_named_with_caller(
        &self,
        name: &str,
        args_json: &str,
        caller: Option<&CallerIdentity>,
        now_ms: u64,
    ) -> Result<CompletedRun, ServiceError> {
        let script = self
            .find(name)
            .ok_or_else(|| ServiceError::NotFound(format!("workflow {name}")))?;
        let source = std::fs::read_to_string(&script.path).map_err(io)?;
        self.run_source_with_caller(&script.meta.name, &source, args_json, caller, now_ms)
    }

    /// 跑一段内联脚本。
    pub fn run_source(
        &self,
        name: &str,
        source: &str,
        now_ms: u64,
    ) -> Result<CompletedRun, ServiceError> {
        self.run_source_with_args(name, source, "null", now_ms)
    }

    /// 跑一段内联脚本，并把 `args` 只读注入脚本。
    pub fn run_source_with_args(
        &self,
        name: &str,
        source: &str,
        args_json: &str,
        now_ms: u64,
    ) -> Result<CompletedRun, ServiceError> {
        self.run_source_with_caller(name, source, args_json, None, now_ms)
    }

    /// 带调用方身份跑一段内联脚本。
    pub fn run_source_with_caller(
        &self,
        name: &str,
        source: &str,
        args_json: &str,
        caller: Option<&CallerIdentity>,
        now_ms: u64,
    ) -> Result<CompletedRun, ServiceError> {
        let run_id = uuid::Uuid::new_v4().to_string();
        self.run_source_full(&run_id, name, source, args_json, caller, now_ms)
    }

    /// 用已有运行标识跑一段脚本。
    pub fn run_source_with_id(
        &self,
        run_id: &str,
        name: &str,
        source: &str,
        args_json: &str,
        now_ms: u64,
    ) -> Result<CompletedRun, ServiceError> {
        self.run_source_full(run_id, name, source, args_json, None, now_ms)
    }

    /// 带调用方会话跑一段脚本；会话会随受理请求交给任务登记端口。
    pub fn run_source_with_session(
        &self,
        name: &str,
        source: &str,
        args_json: &str,
        session_id: Option<&str>,
        now_ms: u64,
    ) -> Result<CompletedRun, ServiceError> {
        let caller = session_id.map(|session| CallerIdentity::new(session, session));
        self.run_source_with_caller(name, source, args_json, caller.as_ref(), now_ms)
    }

    /// 一次运行的完整入口：构造受理输入并交给运行器。
    fn run_source_full(
        &self,
        run_id: &str,
        name: &str,
        source: &str,
        args_json: &str,
        caller: Option<&CallerIdentity>,
        now_ms: u64,
    ) -> Result<CompletedRun, ServiceError> {
        let input = crate::workflow::runs::acceptance::AcceptanceInput {
            run_id,
            name,
            description: name,
            source,
            directory: &self.directory,
            now_ms,
            session_id: caller.map(|caller| caller.session_id.as_str()),
        };
        let config = ExecutionConfig {
            quota: self.quota,
            depth: 0,
            sub_workflows: self.sub_workflows.clone(),
            args_json: args_json.to_owned(),
            reuse: Vec::new(),
            caller: caller.cloned(),
        };
        run_with_config(
            input,
            self.registrar.as_ref(),
            self.sink.as_ref(),
            Arc::clone(&self.dispatcher),
            config,
        )
        .map_err(ServiceError::Run)
    }

    /// 以一次已停止运行为源，复用成功前缀后再跑一次。
    pub fn resume(&self, previous_run_id: &str, now_ms: u64) -> Result<CompletedRun, ServiceError> {
        let run_directory = self.directory.join(previous_run_id);
        let state = snapshot::read_snapshot(&run_directory.join("run.json")).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                ServiceError::NotFound(format!("run {previous_run_id}"))
            } else {
                io(error)
            }
        })?;
        if state.status == RunStatus::Running {
            return Err(ServiceError::Control(
                "the previous run is still running".to_owned(),
            ));
        }
        let events = journal::read(&run_directory.join("journal.jsonl")).map_err(io)?;
        let reuse = crate::workflow::runs::resume::reusable_from_journal(&events);
        let args_json = reuse
            .first()
            .map(|entry| entry.fingerprint.run_args_json.clone())
            .unwrap_or_default();
        let source = std::fs::read_to_string(run_directory.join("script.js")).map_err(io)?;
        let run_id = uuid::Uuid::new_v4().to_string();
        let input = crate::workflow::runs::acceptance::AcceptanceInput {
            run_id: &run_id,
            name: &state.name,
            description: &state.name,
            source: &source,
            directory: &self.directory,
            now_ms,
            session_id: None,
        };
        let config = ExecutionConfig {
            quota: self.quota,
            depth: 0,
            sub_workflows: self.sub_workflows.clone(),
            args_json,
            reuse,
            caller: None,
        };
        run_with_config(
            input,
            self.registrar.as_ref(),
            self.sink.as_ref(),
            Arc::clone(&self.dispatcher),
            config,
        )
        .map_err(ServiceError::Run)
    }

    /// 按名称后台启动一次运行，立即返回运行标识。
    pub fn start_named(&self, name: &str, now_ms: u64) -> Result<String, ServiceError> {
        self.start_named_with_args(name, "null", now_ms)
    }

    /// 按名称后台启动一次运行，并把 `args` 只读注入脚本。
    pub fn start_named_with_args(
        &self,
        name: &str,
        args_json: &str,
        now_ms: u64,
    ) -> Result<String, ServiceError> {
        self.start_named_with_options(name, args_json, None, now_ms)
    }

    /// 带调用方会话与入参在后台启动一次命名运行。
    pub fn start_named_with_options(
        &self,
        name: &str,
        args_json: &str,
        caller: Option<&CallerIdentity>,
        now_ms: u64,
    ) -> Result<String, ServiceError> {
        let script = self
            .find(name)
            .ok_or_else(|| ServiceError::NotFound(format!("workflow {name}")))?;
        let source = std::fs::read_to_string(&script.path).map_err(io)?;
        let run_id = uuid::Uuid::new_v4().to_string();
        let service = self.clone();
        let run_name = script.meta.name.clone();
        let args_json = args_json.to_owned();
        let caller = caller.cloned();
        let started_id = run_id.clone();
        std::thread::spawn(move || {
            let _ = service.run_source_full(
                &run_id,
                &run_name,
                &source,
                &args_json,
                caller.as_ref(),
                now_ms,
            );
        });
        Ok(started_id)
    }

    /// 中止一次运行。
    pub fn abort(&self, run_id: &str, at_ms: u64) -> Result<ControlOutcome, ServiceError> {
        self.control(run_id, ControlAction::Abort { at_ms })
    }

    /// 跳过某个代理。
    pub fn skip(&self, run_id: &str, agent_id: &str) -> Result<ControlOutcome, ServiceError> {
        self.control(
            run_id,
            ControlAction::Skip {
                agent_id: agent_id.to_owned(),
            },
        )
    }

    /// 重试某个失败代理。
    pub fn retry(&self, run_id: &str, agent_id: &str) -> Result<ControlOutcome, ServiceError> {
        self.control(
            run_id,
            ControlAction::Retry {
                agent_id: agent_id.to_owned(),
            },
        )
    }

    /// 读快照、执行控制动作、写回快照与归档。
    fn control(&self, run_id: &str, action: ControlAction) -> Result<ControlOutcome, ServiceError> {
        let run_directory = self.directory.join(run_id);
        let snapshot_path = run_directory.join("run.json");
        let mut state = snapshot::read_snapshot(&snapshot_path).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                ServiceError::NotFound(format!("run {run_id}"))
            } else {
                io(error)
            }
        })?;
        let outcome = crate::workflow::runs::control::apply(&mut state, action)
            .map_err(|error| ServiceError::Control(error.to_string()))?;
        snapshot::write_snapshot(&snapshot_path, &state).map_err(io)?;
        journal::append(&run_directory.join("journal.jsonl"), &outcome.journal).map_err(io)?;
        Ok(outcome)
    }

    /// 按名称查已发现脚本。
    fn find(&self, name: &str) -> Option<WorkflowScript> {
        discover(&self.roots)
            .into_iter()
            .find(|script| script.name == name)
    }
}

/// 把 IO 错误收成服务错误。
fn io(error: std::io::Error) -> ServiceError {
    ServiceError::Io(error.to_string())
}
