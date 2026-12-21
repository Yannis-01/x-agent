//! 端到端运行（单元级）：受理 → 执行 → 记录 → 终态产物。
//!
//! 这是把已有积木串起来的编排层：受理走 [`accept`]，执行走 [`execute`]，执行
//! 期间每个代理的终态写进运行归档与快照，最后写终态输出文件。真实接线（任务槽、
//! 子代理槽、事件总线）由装配方实现本模块使用的端口。

use std::path::Path;
use std::sync::Arc;

use crate::workflow::execution::sandbox::{
    AgentDispatcher, ExecutionConfig, ExecutionError, ExecutionOutcome, PhaseEvent,
    execute_with_config,
};
use crate::workflow::runs::acceptance::{
    AcceptanceInput, AcceptedRun, Rejection, RunEventSink, TaskRegistrar, accept,
};
use crate::workflow::runs::journal::{self, JournalEvent};
use crate::workflow::runs::snapshot::{self, RunOutput};
use crate::workflow::runs::state::{AgentState, AgentStatus, RunState, RunStatus};

/// 端到端运行失败的原因。
#[derive(Debug)]
pub enum RunError {
    /// 受理被拒：脚本不合规或任务登记失败。
    Rejected(Rejection),
    /// 脚本执行失败；失败产物已尽量落盘。
    Execution(ExecutionError),
    /// 落盘失败。
    Storage(String),
    /// 状态迁移失败。
    Transition(String),
}

impl std::fmt::Display for RunError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rejected(rejection) => write!(formatter, "{rejection}"),
            Self::Execution(error) => write!(formatter, "{error}"),
            Self::Storage(detail) => write!(formatter, "workflow artifacts failed: {detail}"),
            Self::Transition(detail) => {
                write!(formatter, "workflow state transition failed: {detail}")
            }
        }
    }
}

impl std::error::Error for RunError {}

/// 一次成功运行的结果。
#[derive(Clone, Debug, PartialEq)]
pub struct CompletedRun {
    /// 受理产物（脚本快照、运行快照、归档、任务编号）。
    pub accepted: AcceptedRun,
    /// 执行结果（返回值、日志、代理记录）。
    pub outcome: ExecutionOutcome,
    /// 终态运行状态。
    pub state: RunState,
}

/// 跑一次完整的运行。
pub fn run(
    input: AcceptanceInput<'_>,
    registrar: &dyn TaskRegistrar,
    sink: &dyn RunEventSink,
    dispatcher: Arc<dyn AgentDispatcher>,
) -> Result<CompletedRun, RunError> {
    run_with_config(
        input,
        registrar,
        sink,
        dispatcher,
        ExecutionConfig::default(),
    )
}

/// 按显式执行配置跑一次完整的运行。
pub fn run_with_config(
    input: AcceptanceInput<'_>,
    registrar: &dyn TaskRegistrar,
    sink: &dyn RunEventSink,
    dispatcher: Arc<dyn AgentDispatcher>,
    config: ExecutionConfig,
) -> Result<CompletedRun, RunError> {
    let accepted = accept(input, registrar, sink).map_err(RunError::Rejected)?;
    let run_args_json = config.args_json.clone();
    let outcome = execute_with_config(input.source, dispatcher, config);
    let mut state = snapshot::read_snapshot(&accepted.snapshot).map_err(storage)?;
    let status = match &outcome {
        Ok(outcome) => {
            for message in &outcome.logs {
                append(
                    &accepted.journal,
                    JournalEvent::Log {
                        message: message.clone(),
                    },
                )?;
            }
            for event in &outcome.phase_events {
                match event {
                    PhaseEvent::Entered(title) => {
                        let _ = state.enter_phase(title);
                        append(
                            &accepted.journal,
                            JournalEvent::PhaseEntered {
                                title: title.clone(),
                            },
                        )?;
                    }
                    PhaseEvent::Completed(title) => {
                        let _ = state.complete_phase(title);
                        append(
                            &accepted.journal,
                            JournalEvent::PhaseCompleted {
                                title: title.clone(),
                            },
                        )?;
                    }
                }
            }
            record_agents(
                &accepted.journal,
                &mut state,
                &outcome.agents,
                &run_args_json,
            )?;
            RunStatus::Completed
        }
        Err(_) => RunStatus::Failed,
    };
    let error = match &outcome {
        Ok(_) => None,
        Err(error) => Some(error.to_string()),
    };
    state
        .finish(status, input.now_ms, error.clone())
        .map_err(|error| RunError::Transition(error.to_string()))?;
    snapshot::write_snapshot(&accepted.snapshot, &state).map_err(storage)?;
    append(&accepted.journal, JournalEvent::RunFinished { status })?;
    sink.run_finished(&accepted.run_id, status, error.clone());
    let output = RunOutput {
        run_id: accepted.run_id.clone(),
        name: state.name.clone(),
        status,
        result: match &outcome {
            Ok(outcome) => Some(outcome.result.clone()),
            Err(_) => None,
        },
        error,
        logs: match &outcome {
            Ok(outcome) => outcome.logs.clone(),
            Err(_) => Vec::new(),
        },
    };
    snapshot::write_output(&accepted.output, &output).map_err(storage)?;
    match outcome {
        Ok(outcome) => Ok(CompletedRun {
            accepted,
            outcome,
            state,
        }),
        Err(error) => Err(RunError::Execution(error)),
    }
}

/// 把代理终态写进快照并追加归档事件。
fn record_agents(
    journal: &Path,
    state: &mut RunState,
    agents: &[crate::workflow::execution::sandbox::AgentRecord],
    run_args_json: &str,
) -> Result<(), RunError> {
    for record in agents {
        let agent_id = uuid::Uuid::new_v4().to_string();
        append(
            journal,
            JournalEvent::AgentQueued {
                agent_id: agent_id.clone(),
                key: None,
                label: record.prompt.clone(),
            },
        )?;
        append(
            journal,
            JournalEvent::AgentStarted {
                agent_id: agent_id.clone(),
            },
        )?;
        match record.status {
            AgentStatus::Completed => {
                append(
                    journal,
                    JournalEvent::AgentCompleted {
                        agent_id: agent_id.clone(),
                    },
                )?;
                append(
                    journal,
                    JournalEvent::AgentSucceeded {
                        agent_id: agent_id.clone(),
                        prompt: record.prompt.clone(),
                        options_json: record.options_json.clone(),
                        run_args_json: run_args_json.to_owned(),
                        result: record.value.clone().unwrap_or(serde_json::Value::Null),
                        reused: record.reused,
                    },
                )?;
            }
            _ => append(
                journal,
                JournalEvent::AgentFailed {
                    agent_id: agent_id.clone(),
                    error: record
                        .error
                        .clone()
                        .unwrap_or_else(|| "dispatch failed".to_owned()),
                },
            )?,
        }
        state.agents.push(AgentState {
            agent_id,
            key: None,
            label: record.prompt.clone(),
            status: record.status,
            attempts: 0,
            error: record.error.clone(),
        });
    }
    Ok(())
}

/// 追加一条归档事件。
fn append(path: &Path, event: JournalEvent) -> Result<(), RunError> {
    journal::append(path, &event).map_err(storage)
}

/// 把 IO 错误收成运行失败。
fn storage(error: std::io::Error) -> RunError {
    RunError::Storage(error.to_string())
}
