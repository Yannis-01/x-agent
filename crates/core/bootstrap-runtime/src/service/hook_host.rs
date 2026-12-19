//! Core 提供的声明式 Hooks 宿主实现。
//!
//! 只授予 Core 自身已经拥有的能力，其余一律沿用契约的失败关闭默认值（拒绝或不可用）：
//! - 工作区信任：`LocalService` 打开的进程工作区由宿主选定，批处理按已信任处理；
//! - 权限：允许放行、工具输入改写与上下文注入；不允许 hook 扩大会话环境变量；
//! - 会话环境变量：Core 目前没有会话环境变量载体，返回空映射而不是伪造变量；
//! - HTTP 目的地授权：只放行本机回环地址，其余目的地拒绝；
//! - JavaScript 匹配器、回调：本进程不提供，保持拒绝。
use hook_management_contracts::{
    CallbackOutput, CallbackRef, ExecuteCodeAgentHookRequest, HookError, HookFuture, HookGrants,
    HookHandler, HookHost, HookInvocation, HookRawOutput, HookResult, PromptRequest, PromptRunner,
    ReadonlyAgentRequest, ReadonlyAgentRunner,
};
use mcp_contracts::hooks::{McpToolHookExecutor, McpToolHookExecutorService, McpToolHookRequest};
use serde_json::Value;
use std::collections::BTreeMap;
use tool_execution_contracts::ToolAuthority;

/// 生产启动装配使用的宿主。命令处理器由插件内的 `NativeHookHost` 经
/// `SubprocessExecutor` 执行，其余处理器类型交回这里并明确报不可用。
pub(crate) struct CoreHookHost {
    mcp: std::sync::Mutex<Option<std::sync::Arc<dyn McpToolHookExecutor>>>,
    agent: std::sync::Mutex<Option<ReadonlyAgentRunner>>,
    prompt: std::sync::Mutex<Option<PromptRunner>>,
    authority: ToolAuthority,
}

impl CoreHookHost {
    pub(crate) fn new() -> Self {
        Self {
            mcp: std::sync::Mutex::new(None),
            agent: std::sync::Mutex::new(None),
            prompt: std::sync::Mutex::new(None),
            authority: ToolAuthority::new(),
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/service/hook_host/tests.rs"]
mod tests;

impl HookHost for CoreHookHost {
    fn workspace_trusted<'a>(
        &'a self,
        _request: &'a ExecuteCodeAgentHookRequest,
    ) -> HookFuture<'a, bool> {
        // 服务只服务本机用户，工作区由启动参数选定；宿主在此声明该工作区已信任。
        Box::pin(async { Ok(true) })
    }

    fn callback<'a>(
        &'a self,
        _call: &'a HookInvocation,
        _reference: &'a CallbackRef,
    ) -> HookFuture<'a, CallbackOutput> {
        Box::pin(async { Err(HookError::Unavailable("callback provider".into())) })
    }

    fn environment<'a>(
        &'a self,
        _call: &'a HookInvocation,
    ) -> HookFuture<'a, BTreeMap<String, String>> {
        // 没有会话环境变量载体，不把进程环境当作会话环境注入；但允许宿主
        // 显式把钩子子进程的 HOME 指到可写目录。
        let mut environment = BTreeMap::new();
        if let Some(home) = std::env::var_os("CODEAGENT_HOOK_HOME")
            .filter(|value| !value.is_empty())
            .map(std::path::PathBuf::from)
        {
            let _ = std::fs::create_dir_all(&home);
            let home = home.to_string_lossy().into_owned();
            environment.insert("HOME".to_owned(), home.clone());
            environment.insert("USERPROFILE".to_owned(), home);
        }
        Box::pin(async move { Ok(environment) })
    }

    fn authorize_http<'a>(
        &'a self,
        _call: &'a HookInvocation,
        _url: &'a str,
        addresses: &'a [std::net::IpAddr],
    ) -> HookFuture<'a, ()> {
        // Hook 配置来自用户自己的 settings，与 command 型 hook 同一信任级别；本机回环
        // 地址用于本地验证服务，放行。非回环目的地拒绝，避免把会话数据发往外部。
        Box::pin(async move {
            if !addresses.is_empty() && addresses.iter().all(|ip| ip.is_loopback()) {
                Ok(())
            } else {
                Err(HookError::Denied("HTTP destination not approved".into()))
            }
        })
    }

    fn authorize<'a>(&'a self, _call: &'a HookInvocation) -> HookFuture<'a, HookGrants> {
        Box::pin(async {
            Ok(HookGrants {
                allow: true,
                rewrite: true,
                context: true,
                environment: false,
            })
        })
    }

    fn matches<'a>(&'a self, _pattern: &'a str, _value: &'a str) -> HookFuture<'a, bool> {
        // 只支持 CodeAgent 方言的正则匹配，由插件内的 matcher 完成。
        Box::pin(async { Err(HookError::Unavailable("JavaScript matcher".into())) })
    }

    fn condition<'a>(&'a self, _rule: &'a str, _input: &'a Value) -> HookFuture<'a, bool> {
        // 没有条件求值器时按放行处理：条件只用于收窄匹配，不放大权限。
        Box::pin(async { Ok(true) })
    }

    fn attach_mcp_executor(&self, executor: McpToolHookExecutorService) {
        *self.mcp.lock().unwrap() = Some(executor.0.clone());
    }

    fn attach_readonly_agent(&self, runner: ReadonlyAgentRunner) {
        *self.agent.lock().unwrap() = Some(runner);
    }

    fn attach_prompt_runner(&self, runner: PromptRunner) {
        *self.prompt.lock().unwrap() = Some(runner);
    }

    fn execute<'a>(&'a self, call: &'a HookInvocation) -> HookFuture<'a, HookRawOutput> {
        Box::pin(async move {
            let HookHandler::McpTool {
                server,
                tool,
                input,
            } = &call.definition.handler
            else {
                // prompt 型：经注入的模型补全执行器同步调用模型。
                if let HookHandler::Prompt { prompt, model } = &call.definition.handler {
                    let runner = self.prompt.lock().unwrap().clone();
                    let Some(runner) = runner else {
                        return Err(HookError::Unavailable("prompt runner".into()));
                    };
                    let value = runner(PromptRequest {
                        session_id: call.request.session_id.clone(),
                        prompt: prompt.clone(),
                        model: model.clone(),
                        hook_name: call.request.hook_name.clone(),
                    })
                    .await?;
                    return Ok(HookRawOutput {
                        exit_code: 0,
                        stdout: value.to_string(),
                        stderr: String::new(),
                        environment_script: None,
                    });
                }
                // agent 型：经注入的只读子代理执行器同步运行。
                if let HookHandler::Agent { prompt, model } = &call.definition.handler {
                    let runner = self.agent.lock().unwrap().clone();
                    let Some(runner) = runner else {
                        return Err(HookError::Unavailable("readonly agent".into()));
                    };
                    let value = runner(ReadonlyAgentRequest {
                        session_id: call.request.session_id.clone(),
                        prompt: prompt.clone(),
                        model: model.clone(),
                        hook_name: call.request.hook_name.clone(),
                    })
                    .await?;
                    return Ok(HookRawOutput {
                        exit_code: 0,
                        stdout: value.to_string(),
                        stderr: String::new(),
                        environment_script: None,
                    });
                }
                return Err(HookError::Unavailable("hook handler".into()));
            };
            let executor = self.mcp.lock().unwrap().clone();
            let Some(executor) = executor else {
                return Err(HookError::Unavailable("mcp executor".into()));
            };
            let session = core_contracts::SessionId::from(call.request.session_id.clone());
            let caller = self
                .authority
                .caller(
                    core_contracts::AgentId::from("hook"),
                    session.clone(),
                    Vec::new(),
                )
                .map_err(|error| HookError::Denied(error.to_string()))?;
            let request = McpToolHookRequest {
                caller,
                session_id: session,
                server: server.clone(),
                tool: tool.clone(),
                arguments: input.clone(),
                event_input: call.request.input.clone(),
                deadline: call.deadline.unwrap_or_else(|| {
                    std::time::Instant::now() + std::time::Duration::from_secs(600)
                }),
                cancellation: core_contracts::CancellationToken::new(),
            };
            let output = executor
                .execute(request)
                .await
                .map_err(|error| HookError::Execution(error.to_string()))?;
            if output.is_error {
                return Err(HookError::Execution("mcp_tool_error".into()));
            }
            let stdout = output
                .content
                .as_array()
                .map(|parts| {
                    parts
                        .iter()
                        .filter(|part| part.get("type").and_then(Value::as_str) == Some("text"))
                        .filter_map(|part| part.get("text").and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            Ok(HookRawOutput {
                exit_code: 0,
                stdout,
                stderr: String::new(),
                environment_script: None,
            })
        })
    }

    fn deliver<'a>(
        &'a self,
        _request: &'a ExecuteCodeAgentHookRequest,
        _result: HookResult,
    ) -> HookFuture<'a, ()> {
        // 结果已由插件的能力层写入会话与工具流水，这里没有额外的宿主投递目标。
        Box::pin(async { Ok(()) })
    }
}
