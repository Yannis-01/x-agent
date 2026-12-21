//! 查询视图：模板列表、运行列表与运行详情。
//!
//! 视图只读产物，不改运行状态；列表扫描运行目录，详情读运行快照、终态输出与
//! 归档。运行目录缺失视为空列表，不报错。

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use workflow_contracts::{WorkflowScript, WorkflowSource};

use crate::workflow::runs::journal::{self, JournalEvent};
use crate::workflow::runs::progress::{self, ProgressEntry};
use crate::workflow::runs::snapshot::{self, RunOutput};
use crate::workflow::runs::state::{AgentState, RunStatus};

/// 模板列表里的一行。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TemplateView {
    /// 模板名称。
    pub name: String,
    /// 描述。
    pub description: String,
    /// 阶段标题。
    pub phases: Vec<String>,
    /// 来源档位。
    pub source: WorkflowSource,
    /// 脚本路径。
    pub path: PathBuf,
}

/// 把发现结果投影成模板列表。
pub fn templates(scripts: &[WorkflowScript]) -> Vec<TemplateView> {
    scripts
        .iter()
        .map(|script| TemplateView {
            name: script.meta.name.clone(),
            description: script.meta.description.clone(),
            phases: script.meta.phases.clone(),
            source: script.source,
            path: script.path.clone(),
        })
        .collect()
}

/// 运行列表里的一行。
#[derive(Clone, Debug, PartialEq)]
pub struct RunSummary {
    /// 运行标识。
    pub run_id: String,
    /// 工作流名称。
    pub name: String,
    /// 受理后登记的任务标识。
    pub task_id: Option<String>,
    /// 状态。
    pub status: RunStatus,
    /// 代理数。
    pub agent_count: usize,
    /// 受理时刻（Unix 毫秒）。
    pub started_at_ms: u64,
    /// 终态时刻；进行中为 `None`。
    pub ended_at_ms: Option<u64>,
    /// 失败原因；没有失败时为 `None`。
    pub error: Option<String>,
}

/// 列出运行目录下的历史运行，按受理时刻倒序。
///
/// 目录不存在时返回空列表；子目录缺少可读快照时跳过。
pub fn list_runs(directory: &Path) -> std::io::Result<Vec<RunSummary>> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut summaries = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Ok(state) = snapshot::read_snapshot(&path.join("run.json")) else {
            continue;
        };
        summaries.push(RunSummary {
            run_id: state.run_id,
            name: state.name,
            task_id: state.task_id,
            status: state.status,
            agent_count: state.agents.len(),
            started_at_ms: state.started_at_ms,
            ended_at_ms: state.ended_at_ms,
            error: state.error,
        });
    }
    summaries.sort_by(|left, right| {
        right
            .started_at_ms
            .cmp(&left.started_at_ms)
            .then_with(|| left.run_id.cmp(&right.run_id))
    });
    Ok(summaries)
}

/// 一次运行的详情视图。
#[derive(Clone, Debug, PartialEq)]
pub struct RunDetail {
    /// 运行标识。
    pub run_id: String,
    /// 工作流名称。
    pub name: String,
    /// 受理后登记的任务标识。
    pub task_id: Option<String>,
    /// 状态。
    pub status: RunStatus,
    /// 受理时刻（Unix 毫秒）。
    pub started_at_ms: u64,
    /// 终态时刻；进行中为 `None`。
    pub ended_at_ms: Option<u64>,
    /// 阶段标题，按声明顺序。
    pub phases: Vec<String>,
    /// 代理列表。
    pub agents: Vec<AgentState>,
    /// 批量进度条目（阶段 + 代理，按登记顺序）。
    pub progress: Vec<ProgressEntry>,
    /// `log()` 追加的日志。
    pub logs: Vec<String>,
    /// 终态结果。
    pub result: Option<Value>,
    /// 失败原因。
    pub error: Option<String>,
    /// 运行归档事件。
    pub journal: Vec<JournalEvent>,
}

/// 读一次运行的详情。
pub fn detail(directory: &Path, run_id: &str) -> std::io::Result<RunDetail> {
    let run_directory = directory.join(run_id);
    let state = snapshot::read_snapshot(&run_directory.join("run.json"))?;
    let output = fs::read(run_directory.join("output.json"))
        .ok()
        .and_then(|content| serde_json::from_slice::<RunOutput>(&content).ok());
    let journal = journal::read(&run_directory.join("journal.jsonl")).unwrap_or_default();
    let (logs, result, output_error) = match output {
        Some(output) => (output.logs, output.result, output.error),
        None => (Vec::new(), None, None),
    };
    let progress = progress::entries(&state, 0);
    Ok(RunDetail {
        run_id: state.run_id,
        name: state.name,
        task_id: state.task_id,
        status: state.status,
        started_at_ms: state.started_at_ms,
        ended_at_ms: state.ended_at_ms,
        phases: state
            .phases
            .iter()
            .map(|phase| phase.title.clone())
            .collect(),
        agents: state.agents,
        progress,
        logs,
        result,
        error: output_error.or(state.error),
        journal,
    })
}
