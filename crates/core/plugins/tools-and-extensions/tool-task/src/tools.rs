//! `TaskOutput` 读取后台任务输出，`TaskStop` 停止任务。
//!
//! 两个工具只依赖 `task_jobs_contracts::TaskJobs` 端口，不接触注册表实现和传输层。
//! 会话归属取自工具运行时验证过的调用上下文，模型无法通过参数读取别的会话的任务。

use core_contracts::SessionId;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use task_jobs_contracts::{JobId, JobsError, ReadOptions, StopCause, StopResult, TaskJobs};
use tool_execution_contracts::{
    ToolBodyOutput, ToolDefinition, ToolEffect, ToolExecution, ToolExecutor, ToolName,
    ToolRawOutput, ToolResult, ToolRuntimeError,
};

pub const TASK_OUTPUT_TOOL_NAME: &str = "TaskOutput";
pub const TASK_STOP_TOOL_NAME: &str = "TaskStop";

/// 阻塞读取的默认与上限等待时长。
const MAX_BLOCK_TIMEOUT: Duration = Duration::from_millis(600_000);
const POLL_INTERVAL: Duration = Duration::from_millis(100);
/// 模型单次可见的输出上限；超出取尾部。
const OUTPUT_LIMIT_BYTES: usize = 32 * 1024;

const TASK_OUTPUT_DESCRIPTION: &str = "DEPRECATED: Prefer using the Read tool on the task's \
output file path instead. Background tasks return their output file path in the tool \
result, and the completion notification carries the same path. Read that file directly.\n\
- Retrieves output from a running or completed background task\n\
- Takes a task_id parameter identifying the task\n\
- Returns the task output along with status information\n\
- Use block=true (default) to wait for task completion\n\
- Use block=false for a non-blocking check of the current status\n\
- timeout is in milliseconds and is capped at 600000";
const TASK_STOP_DESCRIPTION: &str = "Terminate a running background task by its ID.\n\
    - Takes a task_id parameter identifying the task to stop\n\
    - Returns a success or failure status\n\
    - Invoke this tool whenever a long-running task needs to be terminated\n\
    - Stopping a task that already reached a terminal state is a no-op";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskOutputInput {
    task_id: String,
    #[serde(default = "default_true")]
    block: bool,
    #[serde(default)]
    timeout: Option<u64>,
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskStopInput {
    task_id: String,
}

/// 注册表在工具侧的入口。
pub struct TaskTools {
    jobs: Arc<dyn TaskJobs>,
}

impl TaskTools {
    pub fn new(jobs: Arc<dyn TaskJobs>) -> Self {
        Self { jobs }
    }

    fn parse<T: serde::de::DeserializeOwned>(
        name: &ToolName,
        arguments: &Value,
    ) -> Result<T, ToolRuntimeError> {
        serde_json::from_value(arguments.clone()).map_err(|error| ToolRuntimeError::InvalidInput {
            name: name.clone(),
            detail: error.to_string(),
        })
    }

    fn owner(execution: &ToolExecution) -> Result<SessionId, ToolRuntimeError> {
        execution
            .prepared()
            .context()
            .request()
            .session_id
            .clone()
            .ok_or(ToolRuntimeError::Unavailable)
    }

    pub fn output_definition(self: &Arc<Self>) -> Result<ToolDefinition, ToolRuntimeError> {
        let name = ToolName::new(TASK_OUTPUT_TOOL_NAME)?;
        let tool = self.clone();
        let executor_name = name.clone();
        let executor: ToolExecutor = Arc::new(move |execution: ToolExecution| {
            let tool = tool.clone();
            let name = executor_name.clone();
            Box::pin(async move { tool.read_output(name, execution).await })
        });
        Ok(ToolDefinition::new(
            name,
            TASK_OUTPUT_DESCRIPTION,
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["task_id"],
                "properties": {
                    "task_id": {"type": "string"},
                    "block": {"type": "boolean"},
                    "timeout": {"type": "integer"},
                },
            }),
            Vec::new(),
            Some(Arc::new(|_arguments: &Value| {
                Ok(tool_execution_contracts::ToolExecutionMode::Parallel)
            })),
            executor,
            Arc::new(|raw: &ToolRawOutput| {
                let status = raw
                    .value()
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let is_error = matches!(status, "not_found" | "error");
                Ok(ToolResult {
                    content: raw.value().to_string(),
                    structured: Some(raw.value().clone()),
                    is_error,
                    truncated: raw
                        .value()
                        .get("truncated")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                })
            }),
        )?
        .with_effect(ToolEffect::ReadOnly))
    }

    pub fn stop_definition(self: &Arc<Self>) -> Result<ToolDefinition, ToolRuntimeError> {
        let name = ToolName::new(TASK_STOP_TOOL_NAME)?;

        ToolDefinition::new(
            name,
            TASK_STOP_DESCRIPTION,
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["task_id"],
                "properties": {"task_id": {"type": "string"}},
            }),
            Vec::new(),
            None,
            {
                let tool = self.clone();
                Arc::new(move |execution: ToolExecution| {
                    let tool = tool.clone();
                    Box::pin(async move { tool.stop_task(execution).await })
                })
            },
            Arc::new(|raw: &ToolRawOutput| {
                Ok(ToolResult {
                    content: raw.value().to_string(),
                    structured: Some(raw.value().clone()),
                    is_error: false,
                    truncated: false,
                })
            }),
        )
    }

    async fn read_output(
        &self,
        name: ToolName,
        execution: ToolExecution,
    ) -> Result<ToolBodyOutput, ToolRuntimeError> {
        let owner = Self::owner(&execution)?;
        let input: TaskOutputInput =
            Self::parse(&name, execution.prepared().effective_arguments())?;
        let id = JobId::new(input.task_id.clone());
        let Some(view) = self.jobs.get(&id) else {
            return Ok(Self::produced(json!({
                "status": "not_found",
                "task_id": input.task_id,
                "error": "task not found",
            })));
        };
        if view.owner != owner {
            return Ok(Self::produced(json!({
                "status": "not_found",
                "task_id": input.task_id,
                "error": "task not found",
            })));
        }
        let deadline = match input.block {
            true => {
                Some(Duration::from_millis(input.timeout.unwrap_or(30_000)).min(MAX_BLOCK_TIMEOUT))
            }
            false => None,
        };
        let started = std::time::Instant::now();
        loop {
            let view = self.jobs.get(&id);
            let Some(view) = view else {
                return Ok(Self::produced(json!({
                    "status": "not_found",
                    "task_id": input.task_id,
                })));
            };
            let terminal = view.status.is_terminal();
            if !terminal && deadline.is_none() {
                return Ok(Self::produced(json!({
                    "status": "not_ready",
                    "task_id": input.task_id,
                })));
            }
            if !terminal && started.elapsed() >= deadline.unwrap() {
                return Ok(Self::produced(json!({
                    "status": "timeout",
                    "task_id": input.task_id,
                })));
            }
            if terminal {
                break;
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
        let limit = self
            .jobs
            .get(&id)
            .and_then(|view| {
                view.output_file
                    .as_ref()
                    .and_then(|path| std::fs::metadata(path).ok())
            })
            .map(|meta| meta.len())
            .unwrap_or(0);
        let offset = limit.saturating_sub(OUTPUT_LIMIT_BYTES as u64);
        let result = self.jobs.read(
            &id,
            ReadOptions {
                offset,
                limit: OUTPUT_LIMIT_BYTES as u64,
            },
        );
        let result = match result {
            Ok(result) => result,
            Err(JobsError::NotFound(_)) => {
                return Ok(Self::produced(json!({
                    "status": "not_found",
                    "task_id": input.task_id,
                })));
            }
            Err(error) => {
                return Err(ToolRuntimeError::Execution {
                    detail: error.to_string(),
                });
            }
        };
        // 结果已同步交给模型：完成事件照常对外发布，但运行时不再把它作为新输入投递。
        self.jobs.acknowledge(&id);
        Ok(Self::produced(json!({
            "status": "completed",
            "status_word": result.status.resource_status(),
            "task_id": input.task_id,
            "output": String::from_utf8_lossy(&result.output),
            "truncated": offset > 0,
            "output_file": result.output_file.map(|path| path.to_string_lossy().into_owned()),
        })))
    }

    async fn stop_task(
        &self,
        execution: ToolExecution,
    ) -> Result<ToolBodyOutput, ToolRuntimeError> {
        let owner = Self::owner(&execution)?;
        let name = ToolName::new(TASK_STOP_TOOL_NAME)?;
        let input: TaskStopInput = Self::parse(&name, execution.prepared().effective_arguments())?;
        let id = JobId::new(input.task_id.clone());
        let Some(view) = self.jobs.get(&id) else {
            return Ok(Self::produced(json!({
                "status": "not_found",
                "task_id": input.task_id,
                "error": "task not found",
            })));
        };
        if view.owner != owner {
            return Ok(Self::produced(json!({
                "status": "not_found",
                "task_id": input.task_id,
                "error": "task not found",
            })));
        }
        // 与 dsh 一致：读取方自己发起终止后，不再向模型投递完成通知。
        self.jobs.acknowledge(&id);
        match self.jobs.stop(&id, StopCause::User) {
            Ok(StopResult::Requested) => Ok(Self::produced(json!({
                "status": "stopping",
                "task_id": input.task_id,
            }))),
            Ok(StopResult::AlreadyTerminal(status)) => Ok(Self::produced(json!({
                "status": status.resource_status(),
                "task_id": input.task_id,
            }))),
            Ok(StopResult::AlreadyStopping) => Ok(Self::produced(json!({
                "status": "running",
                "task_id": input.task_id,
            }))),
            Err(JobsError::NotFound(_)) => Ok(Self::produced(json!({
                "status": "not_found",
                "task_id": input.task_id,
                "error": "task not found",
            }))),
            Err(JobsError::UnsupportedType(_)) => Ok(Self::produced(json!({
                "status": "unsupported",
                "task_id": input.task_id,
                "error": "this task cannot be stopped",
            }))),
            Err(error) => Err(ToolRuntimeError::Execution {
                detail: error.to_string(),
            }),
        }
    }
    fn produced(value: Value) -> ToolBodyOutput {
        ToolBodyOutput::Produced(ToolRawOutput::new(value))
    }
}
