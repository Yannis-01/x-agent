//! Core 事件与标准 sidecar 事件之间的映射，以及 patch/decision 的消费。

use agent_runtime_contracts::execution_and_scheduling::{LoopPayload, Phase};
use agent_runtime_contracts::services::execution_and_scheduling::LoopPhaseHook;
use agent_runtime_contracts::services::execution_and_scheduling::events::LoopPhaseWaterfall;
use cmdline_contracts::{
    BeforeExecuteDecision, CommandBeforeExecuteArgs, CommandBeforeExecuteEvent, CommandIntent,
    OptionValue,
};
use codeagent_compatibility_plugin_host_manager::standard::PERMISSION_EVENT;
use codeagent_compatibility_plugin_host_manager::{
    DecisionKind, EventNotify, HookContext, HookInvokeRequest, HookInvokeResponse, HookPhase,
    OutcomeKind, PluginOutcome, SidecarBridge, apply_patches,
};
use codeagent_plugin_tool_runtime::{
    ToolAfterPolicyConfig, ToolAfterPolicyPlugin, ToolAskHandlerConfig, ToolAskHandlerPlugin,
    ToolBeforePolicyConfig, ToolBeforePolicyPlugin, ToolInputRewriterConfig,
    ToolInputRewriterPlugin,
};
use context_management_contracts::DecisionAction;
use context_management_contracts::context::context_prompt::TransformHookInput;
use context_management_contracts::context::service::context_prompt::SystemPromptTransformEvent;
use context_management_contracts::session::service::SessionInfoGetEvent;
use context_management_contracts::session::service::{MessageCreatedEvent, SessionCreatedEvent};
use context_management_contracts::session::session::{
    MessageCreatedPayload, SessionCreatedPayload,
};
use context_management_contracts::session_management::compact::PreCompactPayload;
use context_management_contracts::session_management::service::compact::CompactPreCompactEvent;
use cordis_plugin_sdk::{Listener, PluginRunContext};
use core_contracts::KernelMessage;
use goal_contracts::{EventSessionGoalUpdated, SessionGoalUpdatedEvent};
use serde_json::{Value, json};
use shell_contracts::{ShellSpawnEvent, ShellSpawnRequest};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    io,
    sync::Arc,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tool_execution_contracts::{
    AskResolution, PreToolDecision, ScopeKey, ToolAfterFuture, ToolAfterHandler, ToolAfterInput,
    ToolAskEvent, ToolAskHandler, ToolAskInput, ToolAskRoute, ToolBeforeEvaluator,
    ToolBeforeFuture, ToolCall, ToolCallerReference, ToolOutputDraft, ToolPolicyId,
    ToolResultEvent, ToolResultNotice, ToolRuntimeError,
};

const PRIORITY: i64 = i64::MAX;
const DEFAULT_BUDGET_MS: u64 = 10_000;
const LOG_TARGET: &str = "codeagent_extension_sidecar";

async fn invoke_hook(
    bridge: &SidecarBridge,
    event: &'static str,
    phase: HookPhase,
    data: Value,
    session_id: &str,
    agent_id: Option<&str>,
    budget_ms: u64,
) -> Option<HookInvokeResponse> {
    let call_id = next_call_id();
    invoke_hook_with_call_id(
        bridge, event, phase, data, session_id, agent_id, budget_ms, &call_id,
    )
    .await
}

/// 工具链上一次 hook 派发的结果。
enum ToolHookDispatch {
    /// 没有插件声明这个 hook：不派发。
    NoListener,
    /// 派发失败（单元拉起失败、超时、通道断开），每个插件都按基础设施失败计。
    Failed(String),
    /// A resumed execution cannot replay a hook with unknown external effects.
    ReplayBlocked,
    Done(HookInvokeResponse),
}

/// 工具链上的派发：先按清单判有没有监听者，没有时不拉起单元，内建工具照常执行。
#[allow(clippy::too_many_arguments)]
async fn dispatch_tool_hook(
    bridge: &SidecarBridge,
    event: &'static str,
    phase: HookPhase,
    data: Value,
    session_id: &str,
    agent_id: Option<&str>,
    budget_ms: u64,
    call_id: &str,
) -> ToolHookDispatch {
    let permission = event == PERMISSION_EVENT && phase == HookPhase::Decide;
    let tool_call_before = event == "tools/call" && phase == HookPhase::Before;
    if permission
        && (bridge.has_plugins_without_manifest_for_session(session_id)
            || bridge.has_security_plugins_without_manifest_for_session(session_id))
        && let Err(detail) = ensure_permission_manifests(bridge, session_id).await
    {
        return ToolHookDispatch::Failed(detail);
    }
    if tool_call_before
        && bridge.has_security_plugins_without_manifest_for_session(session_id)
        && let Err(error) = bridge
            .ensure_security_plugins_ready_for_session(session_id)
            .await
    {
        return ToolHookDispatch::Failed(
            error
                .detail
                .unwrap_or_else(|| "安全类插件不可用".to_owned()),
        );
    }
    let listeners: Vec<_> = bridge
        .declared_hook_listeners(event, phase)
        .into_iter()
        .filter(|id| bridge.allows_plugin_for_session(id, session_id))
        .collect();
    let required = |id: &str| permission || bridge.is_security_plugin(id);
    if !listeners
        .iter()
        .any(|id| required(id) || !bridge.is_plugin_disabled(id))
    {
        return ToolHookDispatch::NoListener;
    }
    if let Some(recovery) = core_runtime_services::recovery::approval_bridge()
        && !recovery.external_hook()
    {
        return ToolHookDispatch::ReplayBlocked;
    }
    if permission && listeners.iter().any(|id| bridge.is_plugin_disabled(id)) {
        return ToolHookDispatch::Failed(
            "声明权限监听的扩展已被停用：卸载后重新加载该扩展可恢复".to_owned(),
        );
    }
    let skip_dispatch_failure = tool_call_before && !listeners.iter().any(|id| required(id));
    if let Err(error) = bridge.ensure_ready().await {
        if skip_dispatch_failure {
            return ToolHookDispatch::NoListener;
        }
        return ToolHookDispatch::Failed(
            error.detail.unwrap_or_else(|| "扩展单元不可用".to_owned()),
        );
    }
    let mut batch = bridge.snapshot().await.plugins;
    batch.retain(|id| {
        bridge.allows_plugin_for_session(id, session_id) && !bridge.is_plugin_disabled(id)
    });
    if listeners
        .iter()
        .any(|id| required(id) && !batch.contains(id))
    {
        let detail = if permission {
            "声明权限监听的扩展未加载"
        } else {
            "声明 hook 的安全类扩展未加载"
        };
        return ToolHookDispatch::Failed(detail.to_owned());
    }
    if batch.is_empty() {
        return ToolHookDispatch::NoListener;
    }
    let request = hook_request(
        batch, event, phase, data, session_id, agent_id, budget_ms, call_id,
    );
    match bridge.invoke(request).await {
        Ok(response) => ToolHookDispatch::Done(response),
        Err(error) => {
            tracing::warn!(
                target: LOG_TARGET,
                event,
                phase = ?phase,
                kind = ?error.kind,
                "extension.unavailable: hook dispatch failed"
            );
            if skip_dispatch_failure {
                return ToolHookDispatch::NoListener;
            }
            ToolHookDispatch::Failed(
                error
                    .detail
                    .unwrap_or_else(|| "extension unit unavailable".to_owned()),
            )
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn hook_request(
    batch: Vec<String>,
    event: &'static str,
    phase: HookPhase,
    data: Value,
    session_id: &str,
    agent_id: Option<&str>,
    budget_ms: u64,
    call_id: &str,
) -> HookInvokeRequest {
    HookInvokeRequest {
        batch,
        hooks: Vec::new(),
        event: event.to_owned(),
        phase,
        call_id: call_id.to_owned(),
        data: payload_object(data),
        undef: Vec::new(),
        pinned: Vec::new(),
        ctx: HookContext {
            session_id: session_id.to_owned(),
            agent_id: agent_id.map(str::to_owned),
            cwd: Some(workspace()),
            invoke: None,
            frame: None,
        },
        budget_ms,
    }
}

#[allow(clippy::too_many_arguments)]
async fn invoke_hook_with_call_id(
    bridge: &SidecarBridge,
    event: &'static str,
    phase: HookPhase,
    data: Value,
    session_id: &str,
    agent_id: Option<&str>,
    budget_ms: u64,
    call_id: &str,
) -> Option<HookInvokeResponse> {
    let plugin_ids = bridge.snapshot().await.plugins;
    if plugin_ids.is_empty() {
        return None;
    }
    let request = hook_request(
        plugin_ids, event, phase, data, session_id, agent_id, budget_ms, call_id,
    );
    bridge.invoke(request).await.ok()
}

fn workspace() -> String {
    std::env::current_dir()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn next_call_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    format!("core-sidecar-{timestamp}-{sequence}")
}

pub(crate) fn install_chat_message(
    context: &PluginRunContext,
    bridge: &SidecarBridge,
) -> io::Result<()> {
    let bridge = bridge.clone();
    context
        .on(Listener::<LoopPhaseWaterfall>::around(
            move |_, mut input: LoopPhaseHook, next| {
                let bridge = bridge.clone();
                Box::pin(async move {
                    if input.phase == Phase::ModelRequest && input.result.is_none() {
                        input.payload =
                            chat_message(&bridge, input.session_id.as_str(), input.payload).await;
                    }
                    next.run(input).await
                })
            },
        ))
        .map_err(io::Error::other)?;
    Ok(())
}

async fn chat_message(
    bridge: &SidecarBridge,
    session_id: &str,
    mut payload: LoopPayload,
) -> LoopPayload {
    let content = current_user_prompt(&payload);
    let model = payload
        .agent_context
        .presenter
        .model
        .clone()
        .unwrap_or_default();
    let data = json!({
        "sessionID": session_id,
        "role": "user",
        "agent": payload.agent_context.agent_id.as_str(),
        "model": {"providerID": model.provider, "modelID": model.model},
        "messageID": "",
        "content": {"type": "text", "text": content},
        "message": {"role": "user", "content": content},
        "parts": [{"type": "text", "text": content}],
    });
    let Some(response) = invoke_hook(
        bridge,
        "chat/message",
        HookPhase::Before,
        data,
        session_id,
        Some(payload.agent_context.agent_id.as_str()),
        DEFAULT_BUDGET_MS,
    )
    .await
    else {
        return payload;
    };
    let mut view = json!({
        "content": {"type": "text", "text": content},
        "message": {"role": "user", "content": content},
        "parts": [{"type": "text", "text": content}],
    });
    for outcome in &response.plugins {
        // 只有执行成功的结果才消费 patch；失败、未执行与回退成 infrastructure 的未知结果都不改上下文。
        let Some(patches) = outcome
            .patch
            .as_ref()
            .filter(|_| outcome.outcome == OutcomeKind::Ok)
        else {
            continue;
        };
        if apply_patches(&mut view, "chat/message", HookPhase::Before, patches).is_err() {
            return payload;
        }
    }
    if let Some(prompt) = payload.prompt.as_mut()
        && let Some(text) = chat_message_text(&view)
    {
        prompt.text = text;
    }
    payload
}

fn chat_message_text(view: &Value) -> Option<String> {
    if let Some(Value::String(text)) = view.pointer("/content/text") {
        return Some(text.clone());
    }
    if let Some(Value::Object(message)) = view.pointer("/message")
        && let Some(Value::String(text)) = message.get("content")
    {
        return Some(text.clone());
    }
    view.pointer("/parts")
        .and_then(Value::as_array)
        .map(|parts| {
            parts
                .iter()
                .filter_map(|part| part.get("text"))
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n")
        })
        .filter(|text| !text.is_empty())
}

fn current_user_prompt(payload: &LoopPayload) -> String {
    payload
        .prompt
        .as_ref()
        .map(|prompt| prompt.text.clone())
        .or_else(|| {
            payload
                .turn
                .messages
                .iter()
                .rev()
                .find_map(|message| match message {
                    KernelMessage::User(text) => Some(text.clone()),
                    _ => None,
                })
        })
        .unwrap_or_default()
}

pub(crate) fn install_system_transform(
    context: &PluginRunContext,
    bridge: &SidecarBridge,
) -> io::Result<()> {
    let bridge = bridge.clone();
    context
        .on(Listener::<SystemPromptTransformEvent>::around(
            move |_, input: TransformHookInput, next| {
                let bridge = bridge.clone();
                Box::pin(async move {
                    let mut decision = next.run(input).await?;
                    if let Some(system_prompt) =
                        system_transform_prompt(&bridge, &decision.system_prompt).await
                    {
                        decision.system_prompt = system_prompt;
                    }
                    Ok(decision)
                })
            },
        ))
        .map_err(io::Error::other)?;
    Ok(())
}

async fn system_transform_prompt(
    bridge: &SidecarBridge,
    system_prompt: &[String],
) -> Option<Vec<String>> {
    let data = json!({"system": system_prompt});
    let response = invoke_hook(
        bridge,
        "chat/system",
        HookPhase::Transform,
        data,
        "",
        None,
        DEFAULT_BUDGET_MS,
    )
    .await?;
    let mut view = json!({"system": system_prompt});
    if apply_plugin_patches(
        &mut view,
        "chat/system",
        HookPhase::Transform,
        &response.plugins,
    )
    .is_err()
    {
        tracing::warn!("extension system transform patch was invalid");
        return None;
    }
    decode_string_array(view.pointer("/system")?)
}

pub(crate) fn install_session_compacting(
    context: &PluginRunContext,
    bridge: &SidecarBridge,
) -> io::Result<()> {
    let bridge = bridge.clone();
    context
        .on(Listener::<CompactPreCompactEvent>::around(
            move |_, input: PreCompactPayload, next| {
                let bridge = bridge.clone();
                Box::pin(async move {
                    let session_id = input.session_id.to_string();
                    let mut decision = next.run(input).await?;
                    if let Some(instructions) = compacting_instructions(
                        &bridge,
                        &session_id,
                        decision.custom_instructions_override.as_deref(),
                    )
                    .await
                    {
                        decision.action = DecisionAction::Final;
                        decision.custom_instructions_override = Some(instructions);
                    }
                    Ok(decision)
                })
            },
        ))
        .map_err(io::Error::other)?;
    Ok(())
}

pub(crate) fn install_session_info(
    context: &PluginRunContext,
    bridge: &SidecarBridge,
) -> io::Result<()> {
    let bridge = bridge.clone();
    context
        .on(Listener::<SessionInfoGetEvent>::around(
            move |_, body: Value, next| {
                let bridge = bridge.clone();
                Box::pin(async move {
                    let body = next.run(body).await?;
                    Ok(session_info_body(&bridge, body).await)
                })
            },
        ))
        .map_err(io::Error::other)?;
    Ok(())
}

async fn session_info_body(bridge: &SidecarBridge, body: Value) -> Value {
    let session_id = body
        .get("sessionID")
        .or_else(|| body.get("sessionId"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let mut view = json!({"info": body});
    let Some(response) = invoke_hook(
        bridge,
        "session/info",
        HookPhase::Before,
        view.clone(),
        &session_id,
        None,
        DEFAULT_BUDGET_MS,
    )
    .await
    else {
        return view["info"].take();
    };
    if apply_plugin_patches(
        &mut view,
        "session/info",
        HookPhase::Before,
        &response.plugins,
    )
    .is_err()
    {
        tracing::warn!(target: LOG_TARGET, "extension session info patch was invalid");
        return view["info"].take();
    }
    view.get("info").cloned().unwrap_or(Value::Null)
}

async fn compacting_instructions(
    bridge: &SidecarBridge,
    session_id: &str,
    prompt: Option<&str>,
) -> Option<String> {
    let data = json!({
        "prompt": prompt,
        "context": [],
    });
    let response = invoke_hook(
        bridge,
        "session/compact",
        HookPhase::Before,
        data,
        session_id,
        None,
        DEFAULT_BUDGET_MS,
    )
    .await?;
    let mut view = json!({"prompt": prompt, "context": []});
    if apply_plugin_patches(
        &mut view,
        "session/compact",
        HookPhase::Before,
        &response.plugins,
    )
    .is_err()
    {
        tracing::warn!("extension compacting patch was invalid");
        return None;
    }
    let prompt = match view.get("prompt") {
        Some(Value::String(text)) => Some(text.clone()),
        _ => None,
    };
    let context = view
        .get("context")
        .and_then(Value::as_array)
        .and_then(|items| {
            items
                .iter()
                .map(|item| item.as_str())
                .collect::<Option<Vec<_>>>()
        })
        .unwrap_or_default();
    compacting_instruction_text(prompt.as_deref(), &context)
}

fn compacting_instruction_text(prompt: Option<&str>, context: &[&str]) -> Option<String> {
    if context.is_empty() {
        return prompt.map(str::to_owned);
    }
    let context = context.join("\n");
    match prompt {
        Some(prompt) => Some(format!("{prompt}\n\n{context}")),
        None => Some(context),
    }
}

fn decode_string_array(value: &Value) -> Option<Vec<String>> {
    value.as_array().map(|items| {
        items
            .iter()
            .map(|item| item.as_str().unwrap_or_default().to_owned())
            .collect()
    })
}

pub(crate) fn install_command_execute(
    context: &PluginRunContext,
    bridge: &SidecarBridge,
) -> io::Result<()> {
    let bridge = bridge.clone();
    context
        .on(Listener::<CommandBeforeExecuteEvent>::around(
            move |_, args: Arc<CommandBeforeExecuteArgs>, next| {
                let bridge = bridge.clone();
                Box::pin(async move {
                    let decision = next.run(args.clone()).await?;
                    let data = command_intent_data(args.intent());
                    let Some(response) = invoke_hook(
                        &bridge,
                        "commands/execute",
                        HookPhase::Decide,
                        data,
                        "",
                        None,
                        DEFAULT_BUDGET_MS,
                    )
                    .await
                    else {
                        return Ok(decision);
                    };
                    if let PreToolDecision::Deny { reason, .. } = merge_outcomes(&response.plugins)
                    {
                        let reason = if reason.trim().is_empty() {
                            "blocked by extension".to_owned()
                        } else {
                            reason
                        };
                        return Ok(
                            BeforeExecuteDecision::abort(reason).expect("reason is not empty")
                        );
                    }
                    Ok(decision)
                })
            },
        ))
        .map_err(io::Error::other)?;
    Ok(())
}

pub(crate) fn install_shell_env(
    context: &PluginRunContext,
    bridge: &SidecarBridge,
) -> io::Result<()> {
    let bridge = bridge.clone();
    context
        .on(Listener::<ShellSpawnEvent>::around(
            move |_, mut request: ShellSpawnRequest, next| {
                let bridge = bridge.clone();
                Box::pin(async move {
                    if let Some(env) = shell_env(&bridge, &request).await {
                        request.env = env;
                    }
                    next.run(request).await
                })
            },
        ))
        .map_err(io::Error::other)?;
    Ok(())
}

async fn shell_env(
    bridge: &SidecarBridge,
    request: &ShellSpawnRequest,
) -> Option<BTreeMap<OsString, Option<OsString>>> {
    let session_id = request.origin.session_id.as_deref().unwrap_or_default();
    let call_id = request.origin.tool_call_id.as_deref().unwrap_or_default();
    let data = json!({
        "cwd": request.cwd.to_string_lossy(),
        "sessionID": session_id,
        "callID": call_id,
        "env": shell_env_view(&request.env),
    });
    let response = invoke_hook(
        bridge,
        "shell/env",
        HookPhase::Before,
        data,
        session_id,
        None,
        DEFAULT_BUDGET_MS,
    )
    .await?;
    let mut view = json!({"env": shell_env_view(&request.env)});
    if apply_plugin_patches(&mut view, "shell/env", HookPhase::Before, &response.plugins).is_err() {
        tracing::warn!("extension shell env patch was invalid");
        return None;
    }
    view.get("env")
        .and_then(Value::as_object)
        .map(shell_env_from_view)
}

fn shell_env_view(env: &BTreeMap<OsString, Option<OsString>>) -> Value {
    let mut view = serde_json::Map::new();
    for (key, value) in env {
        let key = key.to_string_lossy().into_owned();
        let value = match value {
            Some(value) => Value::String(value.to_string_lossy().into_owned()),
            None => Value::Null,
        };
        view.insert(key, value);
    }
    Value::Object(view)
}

fn shell_env_from_view(
    view: &serde_json::Map<String, Value>,
) -> BTreeMap<OsString, Option<OsString>> {
    view.iter()
        .map(|(key, value)| {
            let key = OsString::from(key);
            let value = match value {
                Value::String(value) => Some(OsString::from(value)),
                _ => None,
            };
            (key, value)
        })
        .collect()
}

fn command_intent_data(intent: &CommandIntent) -> Value {
    let options = intent
        .options
        .iter()
        .map(|(key, value)| {
            let json = match value {
                OptionValue::Present => json!(true),
                OptionValue::Text(text) => json!(text),
            };
            (key.clone(), json)
        })
        .collect::<serde_json::Map<String, Value>>();
    json!({
        "command": intent.id,
        "positionals": intent.positionals,
        "options": options,
    })
}

pub(crate) async fn install_tool_before(
    context: &PluginRunContext,
    bridge: &SidecarBridge,
    scope: ScopeKey,
) -> io::Result<()> {
    let rewriter = SidecarToolHooks {
        bridge: bridge.clone(),
    };
    ToolInputRewriterPlugin::install_owned(
        context.clone(),
        &ToolInputRewriterConfig {
            scope: scope.clone(),
            priority: PRIORITY,
            rewriter: Arc::new(move |input| {
                let hooks = rewriter.clone();
                Box::pin(async move { rewrite_tool_args(&hooks, input).await })
            }),
        },
    )
    .await
    .map_err(io::Error::other)?;

    let evaluator = SidecarToolHooks {
        bridge: bridge.clone(),
    };
    ToolBeforePolicyPlugin::install_owned(
        context.clone(),
        &ToolBeforePolicyConfig {
            id: ToolPolicyId::new(),
            scope,
            priority: PRIORITY,
            middleware: Vec::new(),
            evaluator: Arc::new(move |input| {
                let hooks = evaluator.clone();
                Box::pin(async move { tool_decision(&hooks, input).await }) as ToolBeforeFuture
            }) as ToolBeforeEvaluator,
        },
    )
    .await
    .map_err(io::Error::other)?;
    Ok(())
}

#[derive(Clone)]
struct SidecarToolHooks {
    bridge: SidecarBridge,
}

async fn rewrite_tool_args(
    hooks: &SidecarToolHooks,
    input: Arc<tool_execution_contracts::ToolInputRewriteInput>,
) -> Result<Value, ToolRuntimeError> {
    // 没有监听者或单元不可用：参数原样交给工具（插件按基础设施失败计，不改写）。
    let response = match tool_before_hook(
        hooks,
        input.call(),
        input.caller(),
        input.arguments(),
        input.deadline(),
    )
    .await
    {
        ToolHookDispatch::ReplayBlocked => return Err(ToolRuntimeError::InvalidPreparation),
        ToolHookDispatch::Done(response) => response,
        ToolHookDispatch::NoListener | ToolHookDispatch::Failed(_) => {
            return Ok(input.arguments().clone());
        }
    };
    let mut view = json!({"args": input.arguments().clone()});
    apply_plugin_patches(
        &mut view,
        "tools/call",
        HookPhase::Before,
        &response.plugins,
    )
    .map_err(|detail| ToolRuntimeError::Execution { detail })?;
    let args = view
        .get("args")
        .cloned()
        .ok_or_else(|| ToolRuntimeError::Execution {
            detail: "extension removed /args".to_owned(),
        })?;
    Ok(args)
}

async fn tool_decision(
    hooks: &SidecarToolHooks,
    input: Arc<tool_execution_contracts::ToolPolicyInput>,
) -> Result<PreToolDecision, ToolRuntimeError> {
    let dispatch = tool_before_hook(
        hooks,
        input.call(),
        input.caller(),
        input.effective_arguments(),
        input.deadline(),
    )
    .await;
    if matches!(dispatch, ToolHookDispatch::ReplayBlocked) {
        return Err(ToolRuntimeError::InvalidPreparation);
    }
    Ok(tool_hook_decision(&hooks.bridge, dispatch))
}

fn tool_hook_decision(bridge: &SidecarBridge, dispatch: ToolHookDispatch) -> PreToolDecision {
    let unavailable = || PreToolDecision::Deny {
        code: None,
        reason: "扩展不可用，无法完成工具决策".to_owned(),
    };
    match dispatch {
        ToolHookDispatch::NoListener => PreToolDecision::Allow,
        ToolHookDispatch::ReplayBlocked | ToolHookDispatch::Failed(_) => unavailable(),
        ToolHookDispatch::Done(response) => {
            if response.plugins.iter().any(|outcome| {
                outcome.outcome == OutcomeKind::Infrastructure
                    && bridge.is_security_plugin(&outcome.plugin_id)
            }) {
                unavailable()
            } else {
                merge_outcomes(&response.plugins)
            }
        }
    }
}

async fn tool_before_hook(
    hooks: &SidecarToolHooks,
    call: &ToolCall,
    caller: &ToolCallerReference,
    arguments: &Value,
    deadline: Instant,
) -> ToolHookDispatch {
    tracing::debug!(
        target: LOG_TARGET,
        tool = %call.name.as_str(),
        call_id = %call.call_id.as_str(),
        "tool before hook dispatch"
    );
    let call_id = if call.call_id.as_str().is_empty() {
        next_call_id()
    } else {
        call.call_id.as_str().to_owned()
    };
    dispatch_tool_hook(
        &hooks.bridge,
        "tools/call",
        HookPhase::Before,
        tool_data(call, caller, arguments),
        caller.session_id().as_str(),
        Some(caller.agent_id().as_str()),
        remaining_ms(deadline),
        &call_id,
    )
    .await
}

pub(crate) async fn install_tool_after(
    context: &PluginRunContext,
    bridge: &SidecarBridge,
    scope: ScopeKey,
) -> io::Result<()> {
    let handler_bridge = bridge.clone();
    context
        .plugin(
            ToolAfterPolicyPlugin,
            ToolAfterPolicyConfig {
                id: ToolPolicyId::new(),
                scope,
                priority: PRIORITY,
                handler: Arc::new(move |input: Arc<ToolAfterInput>, draft: ToolOutputDraft| {
                    let bridge = handler_bridge.clone();
                    Box::pin(async move { tool_after(&bridge, input, draft).await })
                        as ToolAfterFuture
                }) as ToolAfterHandler,
            },
        )
        .await
        .map(|_| ())
        .map_err(io::Error::other)
}

async fn tool_after(
    bridge: &SidecarBridge,
    input: Arc<ToolAfterInput>,
    mut draft: ToolOutputDraft,
) -> Result<ToolOutputDraft, ToolRuntimeError> {
    let execution = input.execution();
    tracing::debug!(
        target: LOG_TARGET,
        tool = %execution.call().name.as_str(),
        call_id = %execution.call().call_id.as_str(),
        "tool after hook dispatch"
    );
    // 没有监听者或单元不可用：输出原样保留。
    let response = match dispatch_tool_hook(
        bridge,
        "tools/call",
        HookPhase::After,
        tool_after_data(execution, &draft),
        execution.caller().session_id().as_str(),
        Some(execution.caller().agent_id().as_str()),
        remaining_ms(input.governance_deadline()),
        &next_call_id(),
    )
    .await
    {
        ToolHookDispatch::ReplayBlocked => return Err(ToolRuntimeError::InvalidPreparation),
        ToolHookDispatch::Done(response) => response,
        ToolHookDispatch::NoListener | ToolHookDispatch::Failed(_) => return Ok(draft),
    };
    let mut view = json!({"output": tool_output_view(&draft)});
    apply_plugin_patches(&mut view, "tools/call", HookPhase::After, &response.plugins)
        .map_err(|detail| ToolRuntimeError::Execution { detail })?;
    match view.pointer("/output/output") {
        Some(Value::String(content)) => {
            draft.result.content = content.clone();
            draft.result.truncated = false;
        }
        Some(Value::Object(content)) => {
            if let Some(Value::String(text)) = content.get("content") {
                draft.result.content = text.clone();
            }
            if let Some(metadata) = content.get("metadata") {
                draft.result.structured = (!metadata.is_null()).then(|| metadata.clone());
            }
            if let Some(Value::Bool(is_error)) = content.get("isError") {
                draft.result.is_error = *is_error;
            }
        }
        _ => {}
    }
    Ok(draft)
}

pub(crate) async fn install_permission_ask(
    context: &PluginRunContext,
    bridge: &SidecarBridge,
    scope: ScopeKey,
) -> io::Result<()> {
    let manifest_bridge = bridge.clone();
    let preflight = Listener::<ToolAskEvent>::around(move |_, request, next| {
        let bridge = manifest_bridge.clone();
        Box::pin(async move {
            let session_id = request.input().execution().caller().session_id().as_str();
            if let Err(detail) = ensure_permission_manifests(&bridge, session_id).await {
                return Ok(permission_unavailable(detail));
            }
            next.run(request).await
        })
    });
    let ask_bridge = bridge.clone();
    context
        .plugin(
            ToolAskHandlerPlugin,
            ToolAskHandlerConfig {
                scope,
                priority: PRIORITY,
                handler: Arc::new(move |input: Arc<ToolAskInput>| {
                    // 没有插件声明 permission.ask：交给下一个处理者（用户审批），不由扩展决定。
                    let session_id = input.execution().caller().session_id().as_str();
                    if !ask_bridge.listens_for_session(
                        PERMISSION_EVENT,
                        HookPhase::Decide,
                        session_id,
                    ) {
                        return Ok(ToolAskRoute::Next);
                    }
                    let bridge = ask_bridge.clone();
                    let input = input.clone();
                    Ok(ToolAskRoute::Handle(Box::pin(async move {
                        permission_ask(&bridge, input).await
                    })))
                }) as ToolAskHandler,
                middleware: vec![preflight],
            },
        )
        .await
        .map(|_| ())
        .map_err(io::Error::other)
}

async fn ensure_permission_manifests(
    bridge: &SidecarBridge,
    session_id: &str,
) -> Result<(), String> {
    let security = bridge.has_security_plugins_for_session(session_id);
    if !security && !bridge.has_plugins_without_manifest_for_session(session_id) {
        return Ok(());
    }
    let ready = if bridge.has_security_plugins_without_manifest_for_session(session_id) {
        bridge
            .ensure_security_plugins_ready_for_session(session_id)
            .await
    } else {
        bridge.ensure_ready().await.map(|_| ())
    };
    match ready {
        Ok(()) if bridge.has_plugins_without_manifest_for_session(session_id) => {
            Err("有扩展未上报清单，无法确认权限监听".to_owned())
        }
        Err(error)
            if security
                || bridge.listens_for_session(PERMISSION_EVENT, HookPhase::Decide, session_id) =>
        {
            Err(error.detail.unwrap_or_else(|| {
                if security {
                    "安全类插件不可用"
                } else {
                    "扩展单元不可用"
                }
                .to_owned()
            }))
        }
        _ => Ok(()),
    }
}

fn permission_unavailable(detail: String) -> AskResolution {
    AskResolution::Rejected {
        reason: format!("extension permission hook unavailable: {detail}"),
    }
}

async fn permission_ask(
    bridge: &SidecarBridge,
    input: Arc<ToolAskInput>,
) -> Result<AskResolution, ToolRuntimeError> {
    let execution = input.execution();
    let response = match dispatch_tool_hook(
        bridge,
        PERMISSION_EVENT,
        HookPhase::Decide,
        json!({
            "tool": execution.call().name.as_str(),
            "pattern": execution.subject_path(),
            "metadata": {"reasons": input.reasons()},
        }),
        execution.caller().session_id().as_str(),
        Some(execution.caller().agent_id().as_str()),
        remaining_ms(execution.deadline()),
        &next_call_id(),
    )
    .await
    {
        ToolHookDispatch::ReplayBlocked => return Err(ToolRuntimeError::InvalidPreparation),
        ToolHookDispatch::Done(response) => response,
        // 路由之后监听者被卸载：已认领这次询问，不能再交给下一个处理者。
        ToolHookDispatch::NoListener => return Ok(AskResolution::Unavailable),
        // 权限类监听者失败按拒绝处理。
        ToolHookDispatch::Failed(detail) => {
            return Ok(permission_unavailable(detail));
        }
    };
    match permission_decision(&response.plugins) {
        PreToolDecision::Allow => Ok(AskResolution::Allow),
        PreToolDecision::Deny { reason, .. } => Ok(AskResolution::Rejected { reason }),
        PreToolDecision::Ask { .. } => Err(ToolRuntimeError::Unavailable),
    }
}

pub(crate) fn install_event_notify(
    context: &PluginRunContext,
    bridge: &SidecarBridge,
) -> io::Result<()> {
    let session_bridge = bridge.clone();
    context
        .on(Listener::<SessionCreatedEvent>::observer(
            move |_, payload: SessionCreatedPayload| {
                let bridge = session_bridge.clone();
                async move {
                    notify(&bridge, "session.created", session_event_payload(&payload)).await;
                    Ok(())
                }
            },
        ))
        .map_err(io::Error::other)?;
    let message_bridge = bridge.clone();
    context
        .on(Listener::<MessageCreatedEvent>::observer(
            move |_, payload: MessageCreatedPayload| {
                let bridge = message_bridge.clone();
                async move {
                    notify(&bridge, "message.created", message_event_payload(&payload)).await;
                    Ok(())
                }
            },
        ))
        .map_err(io::Error::other)?;
    let result_bridge = bridge.clone();
    context
        .on(Listener::<ToolResultEvent>::observer(
            move |_, notice: ToolResultNotice| {
                let bridge = result_bridge.clone();
                async move {
                    notify(&bridge, "tool.execute.result", tool_result_payload(&notice)).await;
                    Ok(())
                }
            },
        ))
        .map_err(io::Error::other)?;
    let goal_bridge = bridge.clone();
    context
        .on(Listener::<SessionGoalUpdatedEvent>::observer(
            move |_, payload: EventSessionGoalUpdated| {
                let bridge = goal_bridge.clone();
                async move {
                    notify(
                        &bridge,
                        "session.goal.updated",
                        goal_event_payload(&payload),
                    )
                    .await;
                    Ok(())
                }
            },
        ))
        .map_err(io::Error::other)?;
    Ok(())
}

async fn notify(bridge: &SidecarBridge, event_type: &str, payload: Value) {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let event = EventNotify {
        id: format!("{}-{}", timestamp.as_millis(), event_type.replace('.', "-")),
        plugin_ids: None,
        r#type: event_type.to_owned(),
        timestamp: humantime_timestamp(timestamp),
        replayed: false,
        truncated: false,
        payload: Some(payload_object(payload)),
    };
    if let Err(error) = bridge.notify_event(event).await {
        tracing::warn!(event = event_type, error = ?error, "extension event notify failed");
    }
}

fn humantime_timestamp(value: Duration) -> String {
    let seconds = value.as_secs();
    format!(
        "{}-{:02}-{:02}T00:00:00Z",
        1970 + seconds / 31_536_000,
        1 + seconds / 2_592_000 % 12,
        1 + seconds / 86_400 % 30
    )
}

fn session_event_payload(payload: &SessionCreatedPayload) -> Value {
    json!({"sessionID": payload.session_id.as_str(), "cwd": payload.cwd, "params": payload.params})
}

fn message_event_payload(payload: &MessageCreatedPayload) -> Value {
    json!({"sessionID": payload.session_id.as_str(), "messageID": payload.message_id.0, "uuid": payload.uuid})
}

fn tool_result_payload(notice: &ToolResultNotice) -> Value {
    let result = &notice.result;
    json!({
        "sessionID": result.caller().session_id().as_str(),
        "callID": result.call().call_id.as_str(),
        "tool": result.call().name.as_str(),
        "outcome": format!("{:?}", result.outcome()),
    })
}

fn goal_event_payload(payload: &EventSessionGoalUpdated) -> Value {
    serde_json::to_value(&payload.properties).unwrap_or(Value::Null)
}

fn tool_data(call: &ToolCall, caller: &ToolCallerReference, arguments: &Value) -> Value {
    json!({
        "tool": call.name.as_str(),
        "callID": call.call_id.as_str(),
        "args": arguments,
        "agentID": caller.agent_id().as_str(),
    })
}

fn tool_after_data(
    execution: &tool_execution_contracts::ToolPolicyInput,
    draft: &ToolOutputDraft,
) -> Value {
    json!({
        "tool": execution.call().name.as_str(),
        "callID": execution.call().call_id.as_str(),
        "args": execution.effective_arguments(),
        "output": tool_output_view(draft),
        "isError": draft.result.is_error,
    })
}

fn tool_output_view(draft: &ToolOutputDraft) -> Value {
    json!({
        "output": draft.result.content,
        "title": Value::Null,
        "metadata": draft.result.structured,
    })
}

fn apply_plugin_patches(
    view: &mut Value,
    event: &'static str,
    phase: HookPhase,
    outcomes: &[PluginOutcome],
) -> Result<(), String> {
    for outcome in outcomes {
        let Some(patches) = outcome
            .patch
            .as_ref()
            .filter(|_| outcome.outcome == OutcomeKind::Ok)
        else {
            continue;
        };
        if let Err(error) = apply_patches(view, event, phase, patches) {
            tracing::warn!(target = ?event, plugin = %outcome.plugin_id, detail = %error.detail, "extension patch was skipped");
        }
    }
    Ok(())
}

/// 上游 payload 在边界契约里是 JSON 对象。这里的视图都按对象构造；万一不是，放进 `value` 字段原样带上。
fn payload_object(value: Value) -> serde_json::Map<String, Value> {
    match value {
        Value::Object(map) => map,
        other => serde_json::Map::from_iter([("value".to_owned(), other)]),
    }
}

/// 权限链的合并：任何插件基础设施失败（含不认识的 outcome 回退值）都拒绝；其余同 [`merge_outcomes`]。
fn permission_decision(outcomes: &[PluginOutcome]) -> PreToolDecision {
    if let Some(failed) = outcomes
        .iter()
        .find(|outcome| outcome.outcome == OutcomeKind::Infrastructure)
    {
        return PreToolDecision::Deny {
            code: None,
            reason: format!(
                "extension permission hook failed: {}",
                failed
                    .message
                    .clone()
                    .unwrap_or_else(|| failed.plugin_id.clone())
            ),
        };
    }
    merge_outcomes(outcomes)
}

fn merge_outcomes(outcomes: &[PluginOutcome]) -> PreToolDecision {
    let mut decision = PreToolDecision::Allow;
    for outcome in outcomes {
        if outcome.outcome == OutcomeKind::Thrown {
            decision = strict_decision(
                decision,
                DecisionKind::Deny,
                Some(
                    outcome
                        .message
                        .clone()
                        .unwrap_or_else(|| "extension hook failed".to_owned()),
                ),
            );
            continue;
        }
        // 决定只从执行成功的结果里取；未执行、基础设施失败与回退值不改变决定。
        if outcome.outcome != OutcomeKind::Ok {
            continue;
        }
        if let Some(decision_value) = &outcome.decision {
            decision =
                strict_decision(decision, decision_value.kind, decision_value.reason.clone());
        }
    }
    decision
}

fn strict_decision(
    current: PreToolDecision,
    kind: DecisionKind,
    reason: Option<String>,
) -> PreToolDecision {
    let next = match kind {
        DecisionKind::Allow => PreToolDecision::Allow,
        DecisionKind::Deny => PreToolDecision::Deny {
            code: None,
            reason: reason.unwrap_or_else(|| "extension denied the call".to_owned()),
        },
        DecisionKind::Ask => PreToolDecision::Ask {
            reason: reason.unwrap_or_else(|| "extension requires approval".to_owned()),
        },
    };
    match (current, next) {
        (PreToolDecision::Deny { reason, code }, _)
        | (_, PreToolDecision::Deny { reason, code }) => PreToolDecision::Deny { reason, code },
        (PreToolDecision::Ask { reason }, _) | (_, PreToolDecision::Ask { reason }) => {
            PreToolDecision::Ask { reason }
        }
        _ => PreToolDecision::Allow,
    }
}

fn remaining_ms(deadline: Instant) -> u64 {
    deadline
        .checked_duration_since(Instant::now())
        .map(|remaining| remaining.as_millis() as u64)
        .unwrap_or(1)
}

#[cfg(test)]
#[path = "../../tests/unit/plugin_hooks.rs"]
mod tests;
