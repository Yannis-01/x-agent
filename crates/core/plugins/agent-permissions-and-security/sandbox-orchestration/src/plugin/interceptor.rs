//! 工具执行事件的适配：把事件内容转换成编排层的输入，再把结果转换回工具运行时。
//!
//! 业务插件注册为 `tool.execute` 的环绕处理。每次工具被调用都会经过这里；
//! 只处理 Bash 和 PowerShell 两个命令工具，其余工具原样放行。

use crate::orchestrator::{Call, Handling, OrchestrationError, Orchestrator};
use cordis_plugin_sdk::{Listener, ListenerOptions, PluginRunContext};
use shell_contracts::ShellKind;
use std::{sync::Arc, time::Duration};
use tool_execution_contracts::{
    ToolBodyOutput, ToolExecuteEvent, ToolRawOutput, ToolRuntimeError,
};

/// Bash 工具的名字。
pub const BASH_TOOL_NAME: &str = "Bash";
/// PowerShell 工具的名字。
pub const POWERSHELL_TOOL_NAME: &str = "PowerShell";

/// 注册工具执行事件的处理。
pub fn register(
    ctx: &PluginRunContext,
    orchestrator: Arc<Orchestrator>,
    in_flight: Arc<crate::state::InFlightCalls>,
) -> std::io::Result<()> {
    ctx.on::<ToolExecuteEvent>(
        Listener::around(move |_, request: tool_execution_contracts::ToolExecuteRequest, next| {
            let orchestrator = Arc::clone(&orchestrator);
            let in_flight = Arc::clone(&in_flight);
            Box::pin(async move {
                // 事件内容在调用期间保持不变；复制一份，后面把请求交还给后续流程。
                let input = request.input().clone();
                let Some(kind) = shell_kind(input.input().call().name.as_str()) else {
                    // 不是命令工具：不干预。
                    return next.run(request).await;
                };
                let call = match call_from(kind, &input) {
                    Ok(call) => call,
                    Err(error) => return Err(cordis_plugin_sdk::CallbackError::with_source(error)),
                };
                let Some(_admitted) = in_flight.admit() else {
                    // 调用已满或插件正在停止：不排队，直接报告。
                    return Err(cordis_plugin_sdk::CallbackError::with_source(
                        ToolRuntimeError::Execution {
                            detail: "the sandbox orchestration is busy or retiring; the command was not started".into(),
                        },
                    ));
                };
                let outcome: Result<Handling, OrchestrationError> = orchestrator.handle(call).await;
                match outcome {
                    Ok(Handling::Host) => next.run(request).await,
                    Ok(Handling::HostWithoutSandbox) => {
                        // 注明这次没有在沙箱内执行；工具自己的结果原样返回。
                        let _ = input.defer_context(crate::outcome::outside_summary());
                        next.run(request).await
                    }
                    Ok(Handling::Refused { reason, code }) => Ok(ToolBodyOutput::Denied {
                        reason,
                        code: Some(code.into()),
                    }),
                    Ok(Handling::Produced { output, summary }) => {
                        let _ = input.defer_context(summary);
                        let raw = serde_json::to_value(output).map_err(|error| {
                            cordis_plugin_sdk::CallbackError::with_source(ToolRuntimeError::Execution {
                                detail: error.to_string(),
                            })
                        })?;
                        Ok(ToolBodyOutput::Produced(ToolRawOutput::new(raw)))
                    }
                    Err(error) => Err(cordis_plugin_sdk::CallbackError::with_source(tool_error(error))),
                }
            })
        })
        .options(ListenerOptions::global()),
    )
    .map(|_| ())
    .map_err(std::io::Error::other)
}
fn shell_kind(tool: &str) -> Option<ShellKind> {
    match tool {
        BASH_TOOL_NAME => Some(ShellKind::Bash),
        POWERSHELL_TOOL_NAME => Some(ShellKind::PowerShell),
        _ => None,
    }
}

/// 工具入参里的命令和超时；它们是命令工具整理过的有效参数。
struct ParsedCall {
    command: String,
    timeout: Option<Duration>,
    background: bool,
}

/// 工具运行时只提供“是否已取消”，沙箱需要一个可以传下去的取消令牌，
/// 所以这里用一个后台任务把前者转成后者；调用结束时任务被终止。
pub struct CallWatcher(tokio::task::JoinHandle<()>);

impl std::fmt::Debug for CallWatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CallWatcher")
    }
}

impl Drop for CallWatcher {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn call_from(
    kind: ShellKind,
    input: &tool_execution_contracts::ToolExecutionInput,
) -> Result<Call, ToolRuntimeError> {
    let parsed = parse(kind, input.input().effective_arguments())?;
    let cancellation = core_contracts::CancellationToken::new();
    let watcher = {
        let token = cancellation.clone();
        let view = input.input().cancellation().clone();
        CallWatcher(tokio::spawn(async move {
            while !view.is_cancelled() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            token.cancel();
        }))
    };
    Ok(Call {
        session_id: input.input().caller().session_id().to_string(),
        kind,
        command: parsed.command,
        timeout: parsed.timeout,
        cancelled: input.input().cancellation().is_cancelled(),
        cancellation,
        background: parsed.background,
        _watcher: watcher,
    })
}
fn parse(kind: ShellKind, arguments: &serde_json::Value) -> Result<ParsedCall, ToolRuntimeError> {
    let invalid = |detail: &str| ToolRuntimeError::InvalidInput {
        name: tool_execution_contracts::ToolName::new(match kind {
            ShellKind::Bash => BASH_TOOL_NAME,
            ShellKind::PowerShell => POWERSHELL_TOOL_NAME,
        })
        .expect("constant tool name"),
        detail: detail.into(),
    };
    let Some(command) = arguments.get("command").and_then(serde_json::Value::as_str) else {
        return Err(invalid("command is required"));
    };
    let timeout = match arguments.get("timeout") {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => Some(Duration::from_millis(
            value.as_u64().ok_or_else(|| invalid("timeout must be a whole number of milliseconds"))?,
        )),
    };
    Ok(ParsedCall {
        command: command.to_owned(),
        timeout,
        background: arguments
            .get("run_in_background")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
    })
}

fn tool_error(error: OrchestrationError) -> ToolRuntimeError {
    match error {
        // 与命令工具找不到解释器时的结论一致。
        OrchestrationError::InterpreterMissing(_) => ToolRuntimeError::Unavailable,
        OrchestrationError::NotStarted(detail) | OrchestrationError::Execution(detail) => {
            ToolRuntimeError::Execution { detail }
        }
        OrchestrationError::Unavailable(_) => ToolRuntimeError::Unavailable,
    }
}