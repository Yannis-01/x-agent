//! 受理：校验脚本、落脚本快照、登记运行任务、写运行快照与归档、发运行开始事件。
//!
//! 判定顺序固定：**先落脚本快照**（即使不合规，也要能读回修改）→ 静态合同校验
//! → 登记运行任务（失败则拒绝，不产生运行快照）→ 写运行快照与归档 → 发运行
//! 开始事件。任何一步失败都返回 [`Rejection`]，不会留下"半个运行"。

use std::path::{Path, PathBuf};

use crate::workflow::contract::{self, Diagnostic};
use crate::workflow::runs::journal::{self, JournalEvent};
use crate::workflow::runs::snapshot;
use crate::workflow::runs::state::{PhaseState, RunState, RunStatus};

/// 运行任务登记端口；真实实现接任务运行时服务槽，测试用假实现。
pub trait TaskRegistrar: Send + Sync {
    /// 登记一次运行任务，返回任务编号。
    fn register(&self, request: &RegistrationRequest) -> Result<String, String>;
}

/// 登记一次运行任务所需的上下文。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RegistrationRequest {
    /// 运行标识。
    pub run_id: String,
    /// 工作流名称。
    pub name: String,
    /// 任务描述，用于任务列表展示。
    pub description: String,
    /// 发起运行的调用方会话；登记任务时必填。
    pub session_id: Option<String>,
}

/// 运行事件出口；受理成功后由运行器发 `task.started`。
pub trait RunEventSink: Send + Sync {
    /// 运行任务登记成功。
    fn run_started(&self, run_id: &str, name: &str, task_id: &str);

    /// 运行结束；`summary` 是失败原因或完成摘要。默认什么都不做。
    fn run_finished(&self, _run_id: &str, _status: RunStatus, _summary: Option<String>) {}
}

/// 受理一次运行所需的输入。
#[derive(Clone, Copy, Debug)]
pub struct AcceptanceInput<'a> {
    /// 运行标识，一次运行一个。
    pub run_id: &'a str,
    /// 工作流名称。
    pub name: &'a str,
    /// 任务描述。
    pub description: &'a str,
    /// 脚本原文。
    pub source: &'a str,
    /// 本次运行的产物根目录；每个运行占一个子目录。
    pub directory: &'a Path,
    /// 受理时刻（Unix 毫秒）。
    pub now_ms: u64,
    /// 调用方会话标识；真实任务登记必需。
    pub session_id: Option<&'a str>,
}

/// 受理成功后返回的产物位置与任务编号。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AcceptedRun {
    /// 运行标识。
    pub run_id: String,
    /// 运行任务编号。
    pub task_id: String,
    /// 脚本快照路径。
    pub script_snapshot: PathBuf,
    /// 运行快照路径。
    pub snapshot: PathBuf,
    /// 运行归档路径。
    pub journal: PathBuf,
    /// 终态输出文件路径。
    pub output: PathBuf,
}

/// 受理被拒的原因。
#[derive(Debug)]
pub enum Rejection {
    /// 脚本未通过静态合同校验；脚本快照已落盘。
    InvalidScript(Vec<Diagnostic>),
    /// 运行任务登记失败；脚本快照已落盘。
    RegistrationFailed(String),
    /// 落盘失败。
    Storage(String),
}

impl std::fmt::Display for Rejection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidScript(_) => formatter.write_str("the workflow script is invalid"),
            Self::RegistrationFailed(_) => formatter.write_str("the run task was not registered"),
            Self::Storage(_) => formatter.write_str("the run artifacts could not be written"),
        }
    }
}

impl std::error::Error for Rejection {}

/// 受理一次运行。
pub fn accept(
    input: AcceptanceInput<'_>,
    registrar: &dyn TaskRegistrar,
    sink: &dyn RunEventSink,
) -> Result<AcceptedRun, Rejection> {
    let directory = input.directory.join(input.run_id);
    let script_snapshot = directory.join("script.js");
    write_file(&script_snapshot, input.source)?;
    let meta = match contract::validate(input.source) {
        Ok(meta) => meta,
        Err(diagnostics) => return Err(Rejection::InvalidScript(diagnostics)),
    };
    let request = RegistrationRequest {
        run_id: input.run_id.to_owned(),
        name: input.name.to_owned(),
        description: input.description.to_owned(),
        session_id: input.session_id.map(str::to_owned),
    };
    let task_id = registrar
        .register(&request)
        .map_err(Rejection::RegistrationFailed)?;
    let mut state = RunState::new(input.run_id, input.name, input.now_ms);
    state.task_id = Some(task_id.clone());
    state.phases = meta.phases.into_iter().map(PhaseState::new).collect();
    let snapshot_path = directory.join("run.json");
    snapshot::write_snapshot(&snapshot_path, &state).map_err(storage)?;
    let journal_path = directory.join("journal.jsonl");
    journal::append(
        &journal_path,
        &JournalEvent::RunStarted {
            run_id: input.run_id.to_owned(),
            name: input.name.to_owned(),
        },
    )
    .map_err(storage)?;
    sink.run_started(input.run_id, input.name, &task_id);
    Ok(AcceptedRun {
        run_id: input.run_id.to_owned(),
        task_id,
        script_snapshot,
        snapshot: snapshot_path,
        journal: journal_path,
        output: directory.join("output.json"),
    })
}

/// 写一个文件，父目录不存在时先建出来。
fn write_file(path: &Path, content: &str) -> Result<(), Rejection> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(storage)?;
    }
    std::fs::write(path, content).map_err(storage)
}

/// 把 IO 错误收成拒绝原因；错误文案只保留系统说明，不带提示词或脚本内容。
fn storage(error: std::io::Error) -> Rejection {
    Rejection::Storage(error.to_string())
}
