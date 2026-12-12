//! Adapts typed MCP/model services to the common declarative hook execution protocol.
use hook_management_contracts::*;
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};
pub struct CapabilityHookHost {
    delegate: Arc<dyn HookHost>,
    capabilities: Arc<dyn HookCapabilities>,
}
impl CapabilityHookHost {
    pub fn new(delegate: Arc<dyn HookHost>, capabilities: Arc<dyn HookCapabilities>) -> Self {
        Self {
            delegate,
            capabilities,
        }
    }
}
impl HookHost for CapabilityHookHost {
    fn workspace_trusted<'a>(
        &'a self,
        request: &'a ExecuteCodeAgentHookRequest,
    ) -> HookFuture<'a, bool> {
        self.delegate.workspace_trusted(request)
    }

    fn callback<'a>(
        &'a self,
        call: &'a HookInvocation,
        reference: &'a CallbackRef,
    ) -> HookFuture<'a, CallbackOutput> {
        self.delegate.callback(call, reference)
    }

    fn environment<'a>(
        &'a self,
        call: &'a HookInvocation,
    ) -> HookFuture<'a, BTreeMap<String, String>> {
        self.delegate.environment(call)
    }
    fn authorize_http<'a>(
        &'a self,
        call: &'a HookInvocation,
        url: &'a str,
        ips: &'a [std::net::IpAddr],
    ) -> HookFuture<'a, ()> {
        self.delegate.authorize_http(call, url, ips)
    }
    fn http_environment<'a>(
        &'a self,
        call: &'a HookInvocation,
    ) -> HookFuture<'a, BTreeMap<String, String>> {
        self.delegate.http_environment(call)
    }
    fn authorize<'a>(&'a self, call: &'a HookInvocation) -> HookFuture<'a, HookGrants> {
        self.delegate.authorize(call)
    }
    fn matches<'a>(&'a self, pattern: &'a str, value: &'a str) -> HookFuture<'a, bool> {
        self.delegate.matches(pattern, value)
    }
    fn condition<'a>(&'a self, rule: &'a str, input: &'a Value) -> HookFuture<'a, bool> {
        self.delegate.condition(rule, input)
    }
    fn deliver<'a>(
        &'a self,
        req: &'a ExecuteCodeAgentHookRequest,
        result: HookResult,
    ) -> HookFuture<'a, ()> {
        self.delegate.deliver(req, result)
    }
    fn attach_mcp_executor(&self, executor: mcp_contracts::hooks::McpToolHookExecutorService) {
        self.delegate.attach_mcp_executor(executor);
    }
    fn attach_readonly_agent(&self, runner: hook_management_contracts::ReadonlyAgentRunner) {
        self.delegate.attach_readonly_agent(runner);
    }
    fn attach_prompt_runner(&self, runner: hook_management_contracts::PromptRunner) {
        self.delegate.attach_prompt_runner(runner);
    }
    fn execute<'a>(&'a self, call: &'a HookInvocation) -> HookFuture<'a, HookRawOutput> {
        Box::pin(async move {
            let (output, model) = match &call.definition.handler {
                HookHandler::McpTool {
                    server,
                    tool,
                    input,
                } => {
                    let input = interpolate(input, &call.request.input)?;
                    (
                        self.capabilities.mcp(call, server, tool, input).await?,
                        false,
                    )
                }
                HookHandler::Prompt { prompt, model } => {
                    let prompt = expand_prompt(prompt, &call.request.input)?;
                    (
                        self.capabilities
                            .prompt(call, prompt, model.clone())
                            .await?,
                        true,
                    )
                }
                HookHandler::Agent { prompt, model } => {
                    let prompt = expand_prompt(prompt, &call.request.input)?;
                    (
                        self.capabilities
                            .readonly_agent(call, prompt, model.clone())
                            .await?,
                        true,
                    )
                }
                _ => return self.delegate.execute(call).await,
            };
            if !model && output.get("isError").and_then(Value::as_bool) == Some(true) {
                return Err(HookError::Execution("mcp_tool_error".into()));
            }
            if !model && let Some(content) = output.get("content").and_then(Value::as_array) {
                let stdout = content
                    .iter()
                    .filter(|part| part.get("type").and_then(Value::as_str) == Some("text"))
                    .filter_map(|part| part.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("\n");
                return Ok(HookRawOutput {
                    exit_code: 0,
                    stdout,
                    stderr: String::new(),
                    environment_script: None,
                });
            }
            let output = if model {
                let ok = output.get("ok").and_then(Value::as_bool).ok_or_else(|| {
                    HookError::Execution("model hook response requires boolean ok".into())
                })?;
                if ok {
                    json!({})
                } else {
                    let reason = output
                        .get("reason")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            HookError::Execution("blocking model response requires reason".into())
                        })?;
                    json!({"decision":"block","reason":reason})
                }
            } else {
                output
            };
            Ok(HookRawOutput {
                exit_code: 0,
                stdout: output.to_string(),
                stderr: String::new(),
                environment_script: None,
            })
        })
    }
}
fn expand_prompt(prompt: &str, input: &Value) -> Result<String, HookError> {
    let json = serde_json::to_string(input).map_err(|e| HookError::Invalid(e.to_string()))?;
    let mut rest = prompt;
    let mut output = String::new();
    let mut replaced = false;
    while let Some(start) = rest.find('$') {
        output.push_str(&rest[..start]);
        let tail = &rest[start..];
        if let Some(index) = tail.strip_prefix("$ARGUMENTS[") {
            let end = index
                .find(']')
                .ok_or_else(|| HookError::Invalid("unclosed argument index".into()))?;
            let position: usize = index[..end]
                .parse()
                .map_err(|_| HookError::Invalid("invalid argument index".into()))?;
            if position == 0 {
                output.push_str(&json);
            }
            rest = &index[end + 1..];
            replaced = true;
        } else if let Some(tail) = tail.strip_prefix("$ARGUMENTS") {
            output.push_str(&json);
            rest = tail;
            replaced = true;
        } else {
            let digits = tail[1..].bytes().take_while(u8::is_ascii_digit).count();
            if digits > 0 {
                let position: usize = tail[1..1 + digits]
                    .parse()
                    .map_err(|_| HookError::Invalid("invalid argument index".into()))?;
                if position <= 1 {
                    output.push_str(&json);
                }
                rest = &tail[1 + digits..];
                replaced = true;
            } else {
                output.push('$');
                rest = &tail[1..];
            }
        }
    }
    output.push_str(rest);
    if !replaced {
        output.push('\n');
        output.push_str(&json);
    }
    Ok(output)
}
fn path_value<'a>(input: &'a Value, path: &str) -> Result<&'a Value, HookError> {
    if path == "cwd" {
        return Err(HookError::Invalid("cwd placeholder is not defined".into()));
    }
    let mut value = input;
    for part in path.split('.') {
        value = if value.is_array() {
            part.parse::<usize>()
                .ok()
                .and_then(|index| value.get(index))
        } else {
            value.get(part)
        }
        .ok_or_else(|| HookError::Invalid("MCP placeholder path does not exist".into()))?;
    }
    Ok(value)
}
fn interpolate(value: &Value, input: &Value) -> Result<Value, HookError> {
    match value {
        Value::String(s) if s == "$ARGUMENTS" => Ok(input.clone()),
        Value::String(s) if s.starts_with("${") && s.find('}') == Some(s.len() - 1) => {
            Ok(path_value(input, &s[2..s.len() - 1])?.clone())
        }
        Value::String(s) => {
            let mut rest = s.as_str();
            let mut output = String::new();
            while let Some(start) = rest.find("${") {
                output.push_str(&rest[..start]);
                let tail = &rest[start + 2..];
                let end = tail
                    .find('}')
                    .ok_or_else(|| HookError::Invalid("unclosed MCP placeholder".into()))?;
                let value = path_value(input, &tail[..end])?;
                if let Some(value) = value.as_str() {
                    output.push_str(value);
                } else {
                    output.push_str(&value.to_string());
                }
                rest = &tail[end + 1..];
            }
            output.push_str(rest);
            Ok(Value::String(output))
        }
        Value::Array(values) => values
            .iter()
            .map(|v| interpolate(v, input))
            .collect::<Result<Vec<_>, _>>()
            .map(Value::Array),
        Value::Object(values) => values
            .iter()
            .map(|(k, v)| Ok((k.clone(), interpolate(v, input)?)))
            .collect::<Result<serde_json::Map<_, _>, HookError>>()
            .map(Value::Object),
        _ => Ok(value.clone()),
    }
}
