//! Core 事件与标准 sidecar 事件之间的映射，以及 patch/decision 的消费。

use agent_runtime_contracts::execution_and_scheduling::AgentContext;
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    LoopLifecycleWaterfall, LoopLlmRequestPreArgs, LoopLlmRequestPreWaterfall,
};
use agent_runtime_contracts::services::execution_and_scheduling::loop_events::{
    LoopLifecycleHook, LoopLifecycleStage,
};
use cac_llm_contracts::{
    ModelRequestBeforeArgs, ModelRequestBeforeEvent, ModelRequestFinishedArgs,
    ModelRequestFinishedEvent, ModelRequestView,
};
use codeagent_compatibility_plugin_host_manager::standard::PERMISSION_EVENT;
use codeagent_compatibility_plugin_host_manager::{
    DecisionKind, EventNotify, HookAudience, HookContext, HookInvokeRequest, HookInvokeResponse,
    HookPhase, OutcomeKind, PluginOutcome, SidecarBridge, apply_patches,
};
use codeagent_plugin_sdk_integration::sse_event_bus::SseEventBusService;
use codeagent_plugin_tool_runtime::{
    ToolAfterPolicyConfig, ToolAfterPolicyPlugin, ToolBeforePolicyConfig, ToolBeforePolicyPlugin,
    ToolInputRewriterConfig, ToolInputRewriterPlugin,
};
use context_management_contracts::DecisionAction;
use context_management_contracts::EventEnvelope;
use context_management_contracts::SessionEventEnvelope;
use context_management_contracts::session::service::SessionInfoGetEvent;
use context_management_contracts::session::service::SessionStateRestoredEvent;
use context_management_contracts::session::session::SessionStateRestoredPayload;
use context_management_contracts::session_management::compact::{
    CompactTrigger, PostCompactDecision, PostCompactPayload, PreCompactPayload,
};
use context_management_contracts::session_management::service::compact::{
    CompactPostCompactEvent, CompactPreCompactEvent,
};
use cordis_plugin_sdk::{CallbackError, Listener, PluginRunContext};
use core_contracts::model::MediaType;
use core_contracts::sse_event::ServerEvent;
use core_contracts::structured_model::{
    AdapterCall, AdapterMessage, ContentBlock, ImageSource, MessageContent, Role, SystemBlock,
    ToolSchema,
};
use serde_json::{Value, json};
use shell_contracts::{ShellSpawnEvent, ShellSpawnRequest};
use skill_command_contracts::{
    CommandDefinitionsArgs, CommandDefinitionsHook, HookCommand, SlashCommandBeforeSubmitArgs,
    SlashCommandBeforeSubmitEvent,
};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    ffi::OsString,
    io,
    sync::atomic::{AtomicU64, Ordering},
    sync::{Arc, Mutex},
    time::{Instant, SystemTime, UNIX_EPOCH},
};
use tool_execution_contracts::{
    AskResolution, PreToolDecision, ScopeKey, ToolAfterFuture, ToolAfterHandler, ToolAfterInput,
    ToolAskEvent, ToolAskInput, ToolBeforeEvaluator, ToolBeforeFuture, ToolCall,
    ToolCallerReference, ToolOutputDraft, ToolPolicyId, ToolResultEvent, ToolResultNotice,
    ToolRuntimeError,
};

const PRIORITY: i64 = i64::MAX;
const DEFAULT_BUDGET_MS: u64 = 10_000;
const LOG_TARGET: &str = "codeagent_extension_sidecar";

/// session-scoped 桥接上这些 hook 只服务带会话策略的插件扩展，旧扩展保持此前不
/// 参与的行为；非 session-scoped 桥接保持 `All`。
fn hook_audience(bridge: &SidecarBridge) -> HookAudience {
    if bridge.is_session_scoped() {
        HookAudience::PluginExtensions
    } else {
        HookAudience::All
    }
}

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
    let audience = hook_audience(bridge);
    if permission
        && (bridge.has_plugins_without_manifest_for_session(session_id, audience)
            || bridge.has_security_plugins_without_manifest_for_session(session_id, audience))
        && let Err(detail) = ensure_permission_manifests(bridge, session_id, audience).await
    {
        return ToolHookDispatch::Failed(detail);
    }
    if tool_call_before
        && bridge.has_security_plugins_without_manifest_for_session(session_id, audience)
        && let Err(error) = bridge
            .ensure_security_plugins_ready_for_session(session_id, audience)
            .await
    {
        return ToolHookDispatch::Failed(
            error
                .detail
                .unwrap_or_else(|| "安全类插件不可用".to_owned()),
        );
    }
    let listeners: Vec<_> = bridge
        .declared_hook_listeners(event, phase, audience)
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
    let loaded = bridge.snapshot().await.plugins;
    if listeners
        .iter()
        .any(|id| required(id) && !loaded.contains(id))
    {
        let detail = if permission {
            "声明权限监听的扩展未加载"
        } else {
            "声明 hook 的安全类扩展未加载"
        };
        return ToolHookDispatch::Failed(detail.to_owned());
    }
    // 只把真正声明了这个钩子的插件发给单元；未声明的插件在单元里也只会返回 ok。
    let batch: Vec<String> = listeners
        .into_iter()
        .filter(|id| loaded.contains(id) && !bridge.is_plugin_disabled(id))
        .collect();
    if batch.is_empty() {
        return ToolHookDispatch::NoListener;
    }
    let request = hook_request(
        batch, event, phase, data, session_id, agent_id, budget_ms, call_id,
    );
    match bridge.invoke(request).await {
        Ok(response) => ToolHookDispatch::Done(response),
        Err(error) => {
            agent_telemetry::event!(Warn, "extension.unavailable: hook dispatch failed");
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
    let loaded = bridge.snapshot().await.plugins;
    let plugin_ids: Vec<String> = bridge
        .declared_hook_listeners(event, phase, hook_audience(bridge))
        .into_iter()
        .filter(|id| {
            loaded.contains(id)
                && bridge.allows_plugin_for_session(id, session_id)
                && !bridge.is_plugin_disabled(id)
        })
        .collect();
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

fn chat_message_text(view: &Value) -> Option<String> {
    if let Some(Value::String(text)) = view.pointer("/content/message/content") {
        return Some(text.clone());
    }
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

pub(crate) fn install_model_request(
    context: &PluginRunContext,
    bridge: &SidecarBridge,
) -> io::Result<()> {
    let bridge = bridge.clone();
    context
        .on(Listener::<ModelRequestBeforeEvent>::around(
            move |_, mut args: ModelRequestBeforeArgs, next| {
                let bridge = bridge.clone();
                Box::pin(async move {
                    model_request_hooks(&bridge, &mut args).await;
                    next.run(args).await
                })
            },
        ))
        .map_err(io::Error::other)?;
    Ok(())
}

pub(crate) fn install_loop_llm_request(
    context: &PluginRunContext,
    bridge: &SidecarBridge,
    agents: SharedAgentIndex,
) -> io::Result<()> {
    let bridge = bridge.clone();
    let agents = agents.clone();
    context
        .on(Listener::<LoopLlmRequestPreWaterfall>::around(
            move |_, mut args: LoopLlmRequestPreArgs, next| {
                let bridge = bridge.clone();
                let agents = agents.clone();
                Box::pin(async move {
                    loop_llm_request_hooks(&bridge, &agents, &mut args).await;
                    next.run(args).await
                })
            },
        ))
        .map_err(io::Error::other)?;
    Ok(())
}

/// Loop 生命周期上记录的 Agent 身份，供模型请求事件按 `run_id` 反查。
///
/// `LoopLlmRequestPreArgs` 契约暂无 `AgentContext`，但 `LoopLifecycleWaterfall`
/// 的载荷带完整 Agent 快照，且一定先于第一次模型请求触发。这里用运行标识把
/// 两边接起来，内存中保留最近 256 个运行。
#[derive(Clone, Debug)]
struct AgentContextInfo {
    agent_id: String,
    agent_type: String,
}

pub(crate) type SharedAgentIndex = Arc<Mutex<AgentIndex>>;
const AGENT_INDEX_LIMIT: usize = 256;

#[derive(Default)]
pub(crate) struct AgentIndex {
    agents: HashMap<String, AgentContextInfo>,
    order: VecDeque<String>,
}

impl AgentIndex {
    fn record(&mut self, run_id: String, info: AgentContextInfo) {
        if !self.agents.contains_key(&run_id) {
            self.order.push_back(run_id.clone());
            while self.order.len() > AGENT_INDEX_LIMIT {
                match self.order.pop_front() {
                    Some(evicted) => {
                        self.agents.remove(&evicted);
                    }
                    None => break,
                }
            }
        }
        self.agents.insert(run_id, info);
    }
}

pub(crate) fn shared_agent_index() -> SharedAgentIndex {
    Arc::new(Mutex::new(AgentIndex::default()))
}

fn agent_context_info(index: &SharedAgentIndex, run_id: &str) -> Option<AgentContextInfo> {
    index.lock().ok()?.agents.get(run_id).cloned()
}

/// `loop.llm_request_pre_waterfall` 是语义层的模型请求改写入口：消息、系统提示和
/// 工具清单的变更在这里消费；温度与请求头仍留在模型传输层的事件上。
async fn loop_llm_request_hooks(
    bridge: &SidecarBridge,
    agents: &SharedAgentIndex,
    args: &mut LoopLlmRequestPreArgs,
) {
    let session_id = args.session_id.to_string();
    let agent_info = agent_context_info(agents, &args.run_id.to_string());
    // 旧 CodeAgent 的取值顺序：优先 agentType，缺失时按来源推断 main/subagent。
    let agent = agent_info
        .as_ref()
        .map(|info| info.agent_type.as_str())
        .filter(|agent_type| !agent_type.is_empty())
        .unwrap_or(if args.request.query_source == "subagent" {
            "subagent"
        } else {
            "main"
        });
    let agent_id = agent_info
        .as_ref()
        .map(|info| info.agent_id.as_str())
        .unwrap_or(agent);
    let model = args
        .request
        .model
        .as_ref()
        .map(|model| {
            json!({
                "providerID": model.provider_id.clone().unwrap_or_default(),
                "modelID": model.model_id,
            })
        })
        .unwrap_or_else(|| json!({}));
    system_transform_prompt(bridge, &session_id, &model, &mut args.request.system_prompt).await;

    let original = args.request.messages.clone();
    let mut view = json!({
        "messages": original
            .iter()
            .enumerate()
            .map(message_view)
            .collect::<Vec<_>>(),
    });
    if let Some(response) = invoke_hook(
        bridge,
        "chat/message",
        HookPhase::Transform,
        view.clone(),
        &session_id,
        None,
        DEFAULT_BUDGET_MS,
    )
    .await
        && apply_plugin_patches(
            &mut view,
            "chat/message",
            HookPhase::Transform,
            &response.plugins,
        )
        .is_ok()
        && let Some(messages) = view.pointer("/messages").and_then(Value::as_array)
    {
        args.request.messages = messages
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let before = original.get(index).cloned();
                decode_message(item, before.as_ref())
            })
            .collect();
    }

    chat_message_hooks(
        bridge,
        &mut args.request.messages,
        &session_id,
        agent,
        agent_id,
        &model,
    )
    .await;

    tool_definition_hooks(bridge, &session_id, &mut args.request.tools).await;
}

/// 旧 CodeAgent 的 `tool.definition` 在工具进入模型可见清单前逐个触发，扩展可以改写
/// 工具描述与参数 schema。挂在 `LoopLlmRequestPreWaterfall` 上：`LoopLlmRequestView.tools`
/// 就是本次请求下发给模型的清单；工具目录接口本身是同步的，不能在它里面发异步钩子。
async fn tool_definition_hooks(bridge: &SidecarBridge, session_id: &str, tools: &mut [ToolSchema]) {
    if tools.is_empty() {
        return;
    }
    // 对当前会话可见的插件里没有声明这个钩子时不派发，避免每次模型请求都为
    // 每个工具跑一次往返。
    let listens = bridge
        .declared_hook_listeners("tools/definition", HookPhase::Before, hook_audience(bridge))
        .iter()
        .any(|id| {
            bridge.allows_plugin_for_session(id, session_id) && !bridge.is_plugin_disabled(id)
        });
    if !listens {
        return;
    }
    for tool in tools {
        let definition = json!({
            "description": tool.description.clone(),
            "parameters": tool.input_schema.clone(),
        });
        let data = json!({
            "toolName": tool.name,
            "toolID": tool.name,
            "definition": definition.clone(),
        });
        let Some(response) = invoke_hook(
            bridge,
            "tools/definition",
            HookPhase::Before,
            data,
            session_id,
            None,
            DEFAULT_BUDGET_MS,
        )
        .await
        else {
            continue;
        };
        let mut view = json!({ "definition": definition });
        if apply_plugin_patches(
            &mut view,
            "tools/definition",
            HookPhase::Before,
            &response.plugins,
        )
        .is_err()
        {
            continue;
        }
        let Some(next) = view.get("definition") else {
            continue;
        };
        apply_tool_definition(tool, next);
    }
}

/// 把扩展改写后的工具定义写回 schema。字段缺失时保持原值。
fn apply_tool_definition(tool: &mut ToolSchema, next: &Value) {
    match next.get("description") {
        Some(Value::String(description)) => tool.description = Some(description.clone()),
        // 扩展把描述显式置空表示隐藏描述，与旧 CodeAgent 的写回规则一致。
        Some(Value::Null) => tool.description = None,
        _ => {}
    }
    if let Some(parameters) = next.get("parameters") {
        // 参数 schema 必须是 object 类型的 JSON Schema，或布尔形式的 schema；
        // 其他形态会让本次请求的工具清单非法。
        let valid = match parameters {
            Value::Object(map) => map
                .get("type")
                .and_then(Value::as_str)
                .is_none_or(|kind| kind == "object"),
            Value::Bool(_) => true,
            _ => false,
        };
        if valid {
            tool.input_schema = parameters.clone();
        }
    }
}

/// 旧 CodeAgent 的 `chat.message` 是逐条消息触发：输入带角色与消息标识，
/// 输出的 `content` / `message` / `parts` 允许扩展改写该条消息。改写只影响
/// 本次出站请求，不回写会话；`agent` 由请求来源推断为主代理或子代理。
async fn chat_message_hooks(
    bridge: &SidecarBridge,
    messages: &mut [AdapterMessage],
    session_id: &str,
    agent: &str,
    agent_id: &str,
    model: &Value,
) {
    if !bridge
        .hook_listeners("chat/message", HookPhase::Before)
        .iter()
        .any(|id| bridge.allows_plugin_for_session(id, session_id))
    {
        return;
    }
    for (index, message) in messages.iter_mut().enumerate() {
        let role = match message.role {
            Role::User => "user",
            Role::Assistant => "assistant",
            _ => "unknown",
        };
        let original_text = message_text(message);
        if original_text.is_empty() {
            continue;
        }
        let message_id = format!("message-{index}");
        let record = json!({
            "type": role,
            "message": {"role": role, "content": original_text},
            "uuid": message_id,
            "sessionID": session_id,
        });
        let parts = message_view((index, &*message))
            .pointer("/parts")
            .cloned()
            .unwrap_or_else(|| json!([]));
        let mut data = json!({
            "sessionID": session_id,
            "role": role,
            "index": index,
            "agent": agent,
            "model": model,
            "messageID": message_id,
            "variant": "",
            "content": record.clone(),
            "message": record,
            "parts": parts,
        });
        let Some(response) = invoke_hook(
            bridge,
            "chat/message",
            HookPhase::Before,
            data.clone(),
            session_id,
            Some(agent_id),
            DEFAULT_BUDGET_MS,
        )
        .await
        else {
            continue;
        };
        if apply_plugin_patches(
            &mut data,
            "chat/message",
            HookPhase::Before,
            &response.plugins,
        )
        .is_err()
        {
            continue;
        }
        if let Some(text) = chat_message_text(&data)
            && text != original_text
        {
            message.content = MessageContent::Text(text);
        }
    }
}

fn message_text(message: &AdapterMessage) -> String {
    match &message.content {
        MessageContent::Text(text) => text.clone(),
        MessageContent::Blocks(blocks) => blocks
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

/// 旧 CodeAgent 的系统提示改写：输入字符串数组，输出替换后的字符串数组。
/// 这里保留每个段的 `cache_control`，只在文本变化时替换文本。
async fn system_transform_prompt(
    bridge: &SidecarBridge,
    session_id: &str,
    model: &Value,
    system_prompt: &mut Vec<SystemBlock>,
) {
    let texts = system_prompt
        .iter()
        .map(|block| block.text.clone())
        .collect::<Vec<_>>();
    let mut data = json!({"system": texts});
    if let Some(object) = data.as_object_mut() {
        object.insert("sessionID".to_owned(), Value::String(session_id.to_owned()));
        object.insert("model".to_owned(), model.clone());
    }
    let Some(response) = invoke_hook(
        bridge,
        "chat/system",
        HookPhase::Transform,
        data.clone(),
        session_id,
        None,
        DEFAULT_BUDGET_MS,
    )
    .await
    else {
        return;
    };
    if apply_plugin_patches(
        &mut data,
        "chat/system",
        HookPhase::Transform,
        &response.plugins,
    )
    .is_err()
    {
        return;
    }
    let Some(next) = data.get("system").and_then(decode_string_array) else {
        return;
    };
    let cache_controls = system_prompt
        .iter()
        .map(|block| block.cache_control.clone())
        .collect::<Vec<_>>();
    *system_prompt = next
        .into_iter()
        .enumerate()
        .map(|(index, text)| SystemBlock {
            cache_control: cache_controls.get(index).cloned().flatten(),
            text,
        })
        .collect();
}

pub(crate) fn install_subagent_lifecycle(
    context: &PluginRunContext,
    bridge: &SidecarBridge,
    agents: SharedAgentIndex,
) -> io::Result<()> {
    let bridge = bridge.clone();
    let agents = agents.clone();
    context
        .on(Listener::<LoopLifecycleWaterfall>::around(
            move |_, mut hook: LoopLifecycleHook, next| {
                let bridge = bridge.clone();
                let agents = agents.clone();
                Box::pin(async move {
                    let agent = &hook.payload.agent_context;
                    let info = AgentContextInfo {
                        agent_id: agent.agent_id.as_str().to_owned(),
                        agent_type: agent.agent_type.clone(),
                    };
                    if let Ok(mut index) = agents.lock() {
                        index.record(hook.run_id.to_string(), info);
                    }
                    if hook.payload.agent_context.parent_agent_id.is_some() {
                        match hook.stage {
                            LoopLifecycleStage::BeforeLoopStart => {
                                notify_subagent_start(&bridge, &hook);
                            }
                            LoopLifecycleStage::BeforeLoopEnd => {
                                notify_subagent_after(&bridge, &mut hook).await;
                            }
                            _ => {}
                        }
                    }
                    next.run(hook).await
                })
            },
        ))
        .map_err(io::Error::other)?;
    Ok(())
}

// 子代理开始的提示词仍来自 legacy `prompt` 字段；改写走 LoopPromptWaterfall。
#[allow(deprecated)]
fn notify_subagent_start(bridge: &SidecarBridge, hook: &LoopLifecycleHook) {
    let agent = &hook.payload.agent_context;
    let prompt = hook
        .payload
        .prompt
        .as_ref()
        .map(|prompt| prompt.text.clone())
        .unwrap_or_default();
    let data = subagent_start_data(agent, &prompt);
    let session_id = hook.session_id.to_string();
    let agent_id = agent.agent_id.as_str().to_owned();
    let bridge = bridge.clone();
    tokio::spawn(async move {
        let _ = invoke_hook(
            &bridge,
            "subagent/start",
            HookPhase::Notify,
            data,
            &session_id,
            Some(&agent_id),
            DEFAULT_BUDGET_MS,
        )
        .await;
    });
}

async fn notify_subagent_after(bridge: &SidecarBridge, hook: &mut LoopLifecycleHook) {
    let agent = &hook.payload.agent_context;
    let result = json!({
        "response": hook.payload.turn.model_response,
        "toolResults": serde_json::to_value(&hook.payload.turn.tool_results)
            .unwrap_or_else(|_| json!([])),
    });
    let data = subagent_after_data(agent, result);
    let session_id = hook.session_id.to_string();
    let agent_id = agent.agent_id.as_str().to_owned();
    let Some(response) = invoke_hook(
        bridge,
        "subagent/execute",
        HookPhase::After,
        data,
        &session_id,
        Some(&agent_id),
        DEFAULT_BUDGET_MS,
    )
    .await
    else {
        return;
    };
    apply_subagent_metadata(&mut hook.payload.agent_context, &response);
}

/// 把扩展改写后的 `/metadata` 写回代理扩展属性；无效或部分失败时保持原值。
fn apply_subagent_metadata(agent: &mut Arc<AgentContext>, response: &HookInvokeResponse) {
    let original = agent.extras.clone().unwrap_or_default();
    let mut view = json!({ "metadata": original });
    if apply_plugin_patches(
        &mut view,
        "subagent/execute",
        HookPhase::After,
        &response.plugins,
    )
    .is_err()
    {
        return;
    }
    let Some(metadata) = view.get("metadata").and_then(Value::as_object) else {
        return;
    };
    let extras = metadata
        .iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect::<BTreeMap<_, _>>();
    let mut next = (**agent).clone();
    next.extras = Some(extras);
    *agent = Arc::new(next);
}

fn subagent_start_data(agent: &AgentContext, prompt: &str) -> Value {
    let tools = serde_json::to_value(agent.presenter.tool_policy.clone().unwrap_or_default())
        .unwrap_or_else(|_| json!({}));
    let metadata = serde_json::to_value(agent.extras.clone().unwrap_or_default())
        .unwrap_or_else(|_| json!({}));
    json!({
        "agentId": agent.agent_id.as_str(),
        "prompt": prompt,
        "tools": tools,
        "agentType": agent.agent_type,
        "metadata": metadata,
    })
}

fn subagent_after_data(agent: &AgentContext, result: Value) -> Value {
    let metadata = serde_json::to_value(agent.extras.clone().unwrap_or_default())
        .unwrap_or_else(|_| json!({}));
    json!({
        "sessionID": agent.identity.session_id.to_string(),
        "agentId": agent.agent_id.as_str(),
        "parentAgentId": agent.parent_agent_id.as_ref().map(|id| id.as_str()),
        "agentType": agent.agent_type,
        "result": result,
        "metadata": metadata,
    })
}

async fn model_request_hooks(bridge: &SidecarBridge, args: &mut ModelRequestBeforeArgs) {
    let session_id = args
        .call
        .as_ref()
        .and_then(|call| call.metadata.session_id.clone())
        .unwrap_or_default();
    let agent_id = args
        .call
        .as_ref()
        .and_then(|call| call.metadata.agent_id.clone());
    let model = model_view(&args.model);
    let url = request_url(&args.request);
    let original_body = serde_json::from_slice::<Value>(&args.request.body).ok();
    let mut body = original_body.clone().unwrap_or_else(|| json!({}));
    let mut body_changed = false;

    let params = request_params(&body);
    let data = json!({
        "sessionID": session_id,
        "model": model,
        "modelID": args.model.model_id,
        "agent": agent_id.clone().unwrap_or_else(|| "main".to_owned()),
        "provider": {
            "id": args.model.provider_id.clone().unwrap_or_default(),
            "name": args.model.provider_id.clone().unwrap_or_default(),
        },
        "message": last_user_message(args.call.as_ref()),
        "params": params,
    });
    if let Some(response) = invoke_hook(
        bridge,
        "chat/params",
        HookPhase::Before,
        data,
        &session_id,
        agent_id.as_deref(),
        DEFAULT_BUDGET_MS,
    )
    .await
    {
        let mut view = json!({"params": request_params(&body)});
        if apply_plugin_patches(
            &mut view,
            "chat/params",
            HookPhase::Before,
            &response.plugins,
        )
        .is_ok()
            && let Some(params) = view.pointer("/params")
        {
            apply_request_params(&mut body, params);
            body_changed = true;
        }
    }

    let headers = headers_view(&args.request);
    let data = json!({
        "sessionID": session_id,
        "model": model,
        "agent": agent_id.clone().unwrap_or_else(|| "main".to_owned()),
        "provider": {
            "id": args.model.provider_id.clone().unwrap_or_default(),
            "name": args.model.provider_id.clone().unwrap_or_default(),
        },
        "url": url,
        "message": last_user_message(args.call.as_ref()),
        "headers": headers,
    });
    if let Some(response) = invoke_hook(
        bridge,
        "chat/headers",
        HookPhase::Before,
        data,
        &session_id,
        agent_id.as_deref(),
        DEFAULT_BUDGET_MS,
    )
    .await
    {
        let mut view = json!({"headers": headers_view(&args.request)});
        if apply_plugin_patches(
            &mut view,
            "chat/headers",
            HookPhase::Before,
            &response.plugins,
        )
        .is_ok()
            && let Some(headers) = view.pointer("/headers").and_then(Value::as_object)
        {
            args.request.headers = headers
                .iter()
                .map(|(name, value)| (name.clone(), value.as_str().unwrap_or_default().to_owned()))
                .collect();
        }
    }

    if body_changed && original_body.is_some() {
        args.request.body = serde_json::to_vec(&body).unwrap_or_else(|_| args.request.body.clone());
    }
}

fn model_view(model: &core_contracts::ModelRef) -> Value {
    json!({
        "providerID": model.provider_id.clone().unwrap_or_default(),
        "modelID": model.model_id,
    })
}

fn request_url(request: &ModelRequestView) -> String {
    let mut url = request.path.clone();
    if let Some(query) = &request.query {
        url.push('?');
        url.push_str(query);
    }
    url
}

fn request_params(body: &Value) -> Value {
    let mut params = serde_json::Map::new();
    for field in ["temperature", "top_p", "top_k", "max_tokens", "metadata"] {
        if let Some(value) = body.get(field) {
            let name = match field {
                "top_p" => "topP",
                "top_k" => "topK",
                "max_tokens" => "maxTokens",
                other => other,
            };
            params.insert(name.to_owned(), value.clone());
        }
    }
    Value::Object(params)
}

fn apply_request_params(body: &mut Value, params: &Value) {
    let temperature = params.get("temperature").filter(|value| value.is_number());
    let top_p = params.get("topP").filter(|value| value.is_number());
    let top_k = params.get("topK").filter(|value| value.is_number());
    let max_tokens = params.get("maxTokens").filter(|value| value.is_number());
    let metadata = params.get("metadata").filter(|value| value.is_object());

    if let Some(value) = temperature {
        body["temperature"] = value.clone();
    }
    if let Some(value) = top_p {
        body["top_p"] = value.clone();
    }
    if let Some(value) = top_k {
        body["top_k"] = value.clone();
    }
    if let Some(value) = max_tokens {
        if body.get("max_tokens").is_none() && body.get("max_completion_tokens").is_some() {
            body["max_completion_tokens"] = value.clone();
        } else {
            body["max_tokens"] = value.clone();
        }
    }
    if let Some(value) = metadata {
        let protected_user_id = body
            .pointer("/metadata/user_id")
            .filter(|value| value.is_string())
            .cloned();
        let mut safe = value.clone();
        if let Some(user_id) = protected_user_id
            && let Some(map) = safe.as_object_mut()
        {
            map.insert("user_id".to_owned(), user_id);
        }
        body["metadata"] = safe;
    }
}

fn headers_view(request: &ModelRequestView) -> Value {
    let mut headers = serde_json::Map::new();
    for (name, value) in &request.headers {
        headers.insert(name.clone(), Value::String(value.clone()));
    }
    Value::Object(headers)
}

fn last_user_message(call: Option<&AdapterCall>) -> Value {
    call.and_then(|call| {
        call.messages
            .iter()
            .rev()
            .find(|message| message.role == Role::User)
            .map(|message| message_view((0, message)))
    })
    .unwrap_or(Value::Null)
}

fn message_view((index, message): (usize, &AdapterMessage)) -> Value {
    let role = match message.role {
        Role::User => "user",
        Role::Assistant => "assistant",
        _ => "unknown",
    };
    let mut parts = Vec::new();
    match &message.content {
        MessageContent::Text(text) => parts.push(text_part(index, 0, text)),
        MessageContent::Blocks(blocks) => {
            for (part_index, block) in blocks.iter().enumerate() {
                parts.push(block_view(index, part_index, block));
            }
        }
    }
    json!({
        "info": {
            "id": format!("message-{index}"),
            "role": role,
            "time": {"created": 0},
        },
        "parts": parts,
    })
}

fn text_part(message_index: usize, part_index: usize, text: &str) -> Value {
    json!({
        "type": "text",
        "id": format!("message-{message_index}-part-{part_index}"),
        "messageID": format!("message-{message_index}"),
        "text": text,
    })
}

fn media_type_name(media_type: &MediaType) -> String {
    match media_type {
        MediaType::Jpeg => "image/jpeg".to_owned(),
        MediaType::Png => "image/png".to_owned(),
        MediaType::Other(value) => value.clone(),
        _ => "application/octet-stream".to_owned(),
    }
}

fn block_view(message_index: usize, part_index: usize, block: &ContentBlock) -> Value {
    let mut part = match block {
        ContentBlock::Text { text, .. } => text_part(message_index, part_index, text),
        ContentBlock::Thinking { thinking, .. } => json!({
            "type": "reasoning",
            "id": format!("message-{message_index}-part-{part_index}"),
            "messageID": format!("message-{message_index}"),
            "text": thinking,
            "time": {"start": 0, "end": 0},
        }),
        ContentBlock::ToolUse {
            id, name, input, ..
        } => json!({
            "type": "tool",
            "id": format!("message-{message_index}-part-{part_index}"),
            "messageID": format!("message-{message_index}"),
            "callID": id,
            "tool": name,
            "state": {"status": "pending", "input": input, "raw": input.to_string()},
        }),
        ContentBlock::ToolResult {
            tool_use_id,
            content,
            is_error,
            ..
        } => {
            let text = content.as_ref().map(|content| match content {
                MessageContent::Text(text) => text.clone(),
                MessageContent::Blocks(blocks) => blocks
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::Text { text, .. } => Some(text.clone()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            });
            let failed = is_error.unwrap_or(false);
            let mut state = json!({
                "status": if failed { "error" } else { "completed" },
                "input": {},
                "title": "",
                "metadata": {},
                "time": {"start": 0, "end": 0},
            });
            let text = text.unwrap_or_default();
            if failed {
                state["error"] = Value::String(text);
            } else {
                state["output"] = Value::String(text);
            }
            json!({
                "type": "tool",
                "id": format!("message-{message_index}-part-{part_index}"),
                "messageID": format!("message-{message_index}"),
                "callID": tool_use_id,
                "tool": "",
                "state": state,
            })
        }
        ContentBlock::Image { source, .. } => {
            let (mime, url) = match source {
                ImageSource::Base64 { data, media_type } => {
                    let mime = media_type_name(&media_type);
                    let url = format!("data:{mime};base64,{data}");
                    (mime, url)
                }
                ImageSource::Url { url } => (String::new(), url.clone()),
                _ => (String::new(), String::new()),
            };
            json!({
                "type": "file",
                "id": format!("message-{message_index}-part-{part_index}"),
                "messageID": format!("message-{message_index}"),
                "mime": mime,
                "url": url,
            })
        }
        _ => text_part(message_index, part_index, "[unsupported]"),
    };
    if let Some(object) = part.as_object_mut() {
        object.insert(
            "messageID".to_owned(),
            Value::String(format!("message-{message_index}")),
        );
    }
    part
}

fn decode_message(value: &Value, original: Option<&AdapterMessage>) -> AdapterMessage {
    let fallback = original.cloned().unwrap_or(AdapterMessage {
        role: Role::User,
        content: MessageContent::Text(String::new()),
    });
    let Some(info) = value.get("info") else {
        return fallback;
    };
    let role = match info.get("role").and_then(Value::as_str) {
        Some("user") => Role::User,
        Some("assistant") => Role::Assistant,
        _ => return fallback,
    };
    let Some(parts) = value.get("parts").and_then(Value::as_array) else {
        return fallback;
    };
    let mut blocks = Vec::new();
    for part in parts {
        match part.get("type").and_then(Value::as_str) {
            Some("text") => blocks.push(ContentBlock::Text {
                text: part
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                citations: None,
                cache_control: None,
            }),
            Some("reasoning") => blocks.push(ContentBlock::Thinking {
                thinking: part
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                signature: None,
            }),
            Some("tool") => {
                let state = part.get("state").cloned().unwrap_or_else(|| json!({}));
                match state.get("status").and_then(Value::as_str) {
                    Some("pending") => blocks.push(ContentBlock::ToolUse {
                        id: part
                            .get("callID")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        name: part
                            .get("tool")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        input: state.get("input").cloned().unwrap_or_else(|| json!({})),
                        caller: None,
                        cache_control: None,
                    }),
                    Some(status @ ("completed" | "error")) => {
                        blocks.push(ContentBlock::ToolResult {
                            tool_use_id: part
                                .get("callID")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned(),
                            content: Some(MessageContent::Text(
                                state
                                    .get(if status == "completed" {
                                        "output"
                                    } else {
                                        "error"
                                    })
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_owned(),
                            )),
                            is_error: Some(status == "error"),
                            cache_control: None,
                        });
                    }
                    _ => return fallback,
                }
            }
            _ => return fallback,
        }
    }
    let content = match blocks.as_slice() {
        [ContentBlock::Text { text, .. }] => MessageContent::Text(text.clone()),
        _ => MessageContent::Blocks(blocks),
    };
    AdapterMessage { role, content }
}

pub(crate) fn install_model_response(
    context: &PluginRunContext,
    bridge: &SidecarBridge,
) -> io::Result<()> {
    let bridge = bridge.clone();
    context
        .on(Listener::<ModelRequestFinishedEvent>::around(
            move |_, mut args: ModelRequestFinishedArgs, next| {
                let bridge = bridge.clone();
                Box::pin(async move {
                    text_complete_hooks(&bridge, &mut args).await;
                    next.run(args).await
                })
            },
        ))
        .map_err(io::Error::other)?;
    Ok(())
}

async fn text_complete_hooks(bridge: &SidecarBridge, args: &mut ModelRequestFinishedArgs) {
    let session_id = args
        .call
        .as_ref()
        .and_then(|call| call.metadata.session_id.clone())
        .unwrap_or_default();
    if !bridge
        .hook_listeners("text/complete", HookPhase::After)
        .iter()
        .any(|id| bridge.allows_plugin_for_session(id, &session_id))
    {
        return;
    }
    let message_id = args.reply.message_id.clone().unwrap_or_default();
    for (index, block) in args.reply.content.iter_mut().enumerate() {
        let ContentBlock::Text { text, .. } = block else {
            continue;
        };
        let data = json!({
            "sessionID": session_id,
            "text": text,
            "messageID": message_id,
            "partID": format!("message-{message_id}-part-{index}"),
        });
        let Some(response) = invoke_hook(
            bridge,
            "text/complete",
            HookPhase::After,
            data,
            &session_id,
            None,
            DEFAULT_BUDGET_MS,
        )
        .await
        else {
            continue;
        };
        let mut view = json!({"text": text.clone()});
        if apply_plugin_patches(
            &mut view,
            "text/complete",
            HookPhase::After,
            &response.plugins,
        )
        .is_ok()
            && let Some(Value::String(value)) = view.pointer("/text")
        {
            *text = value.clone();
        }
    }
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

pub(crate) fn install_compaction_autocontinue(
    context: &PluginRunContext,
    bridge: &SidecarBridge,
) -> io::Result<()> {
    let bridge = bridge.clone();
    context
        .on(Listener::<CompactPostCompactEvent>::around(
            move |_, payload: PostCompactPayload, next| {
                let bridge = bridge.clone();
                Box::pin(async move {
                    let view = compaction_autocontinue_view(&payload);
                    let mut decision = next.run(payload).await?;
                    apply_compaction_autocontinue(&bridge, view, &mut decision).await;
                    Ok(decision)
                })
            },
        ))
        .map_err(io::Error::other)?;
    Ok(())
}

async fn apply_compaction_autocontinue(
    bridge: &SidecarBridge,
    view: Value,
    decision: &mut PostCompactDecision,
) {
    let session_id = view
        .get("sessionID")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let mut view = view;
    view["enabled"] = json!(decision.autocontinue_enabled);
    let Some(response) = invoke_hook(
        bridge,
        "session/compact",
        HookPhase::After,
        view,
        &session_id,
        None,
        DEFAULT_BUDGET_MS,
    )
    .await
    else {
        return;
    };
    apply_compaction_autocontinue_patch(decision, &response);
}

fn apply_compaction_autocontinue_patch(
    decision: &mut PostCompactDecision,
    response: &HookInvokeResponse,
) {
    let mut patched = json!({ "enabled": decision.autocontinue_enabled });
    if apply_plugin_patches(
        &mut patched,
        "session/compact",
        HookPhase::After,
        &response.plugins,
    )
    .is_err()
    {
        return;
    }
    if let Some(enabled) = patched.get("enabled").and_then(Value::as_bool) {
        decision.autocontinue_enabled = enabled;
    }
}

fn compaction_autocontinue_view(payload: &PostCompactPayload) -> Value {
    compaction_autocontinue_data(
        &payload.session_id.to_string(),
        compact_trigger_name(payload.trigger),
        &payload.summary,
        payload.candidate.pre_compact_token_count,
        payload.candidate.post_compact_token_count,
        payload.messages.len(),
    )
}

fn compaction_autocontinue_data(
    session_id: &str,
    trigger: &str,
    summary: &str,
    pre_tokens: u64,
    post_tokens: u64,
    message_count: usize,
) -> Value {
    json!({
        "sessionID": session_id,
        "trigger": trigger,
        "summary": summary,
        "overflow": pre_tokens.saturating_sub(post_tokens),
        "messageCount": message_count,
    })
}

fn compact_trigger_name(trigger: CompactTrigger) -> &'static str {
    match trigger {
        CompactTrigger::Manual => "manual",
        CompactTrigger::Auto | CompactTrigger::Reactive => "auto",
    }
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
        agent_telemetry::event!(Warn, "extension session info patch was invalid");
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
        agent_telemetry::event!(Warn, "extension compacting patch was invalid");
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

pub(crate) fn install_command_definitions(
    context: &PluginRunContext,
    bridge: &SidecarBridge,
) -> io::Result<()> {
    let bridge = bridge.clone();
    context
        .on(Listener::<CommandDefinitionsHook>::responder(
            move |_, args: CommandDefinitionsArgs| {
                let bridge = bridge.clone();
                async move { Ok(Some(command_definitions(&bridge, args).await)) }
            },
        ))
        .map_err(io::Error::other)?;
    Ok(())
}

async fn command_definitions(
    bridge: &SidecarBridge,
    args: CommandDefinitionsArgs,
) -> Vec<HookCommand> {
    let commands = args.commands.clone();
    let session_id = args.session_id.clone().unwrap_or_default();
    let command_view = serde_json::to_value(&commands).unwrap_or_else(|_| json!([]));
    let data = json!({
        "sessionID": session_id,
        "commands": command_view,
    });
    let Some(response) = invoke_hook(
        bridge,
        "commands/definitions",
        HookPhase::Before,
        data,
        &session_id,
        None,
        DEFAULT_BUDGET_MS,
    )
    .await
    else {
        return commands;
    };
    let mut view =
        json!({"commands": serde_json::to_value(&commands).unwrap_or_else(|_| json!([]))});
    if apply_plugin_patches(
        &mut view,
        "commands/definitions",
        HookPhase::Before,
        &response.plugins,
    )
    .is_err()
    {
        return args.commands;
    }
    view.pointer("/commands")
        .cloned()
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or(args.commands)
}

/// 会话恢复不上公共事件总线，也不发 `session.created` 或 `message.created`。
/// 参考 hook-management 的 SessionStart：直接订阅领域事件 `session/state-restored`，
/// 桥成 `session.updated` 通知 sidecar，让 Worker 的全局活跃会话在恢复时刻生效。
pub(crate) fn install_session_restore(
    context: &PluginRunContext,
    bridge: &SidecarBridge,
) -> io::Result<()> {
    let bridge = bridge.clone();
    context
        .on(Listener::<SessionStateRestoredEvent>::observer(
            move |_, envelope: EventEnvelope<SessionStateRestoredPayload>| {
                let bridge = bridge.clone();
                async move {
                    let session_id = envelope.session_id();
                    notify(
                        &bridge,
                        "session.updated",
                        json!({
                            "sessionID": session_id.as_str(),
                            "source": "restore",
                        }),
                    )
                    .await;
                    Ok(())
                }
            },
        ))
        .map_err(io::Error::other)?;
    Ok(())
}

pub(crate) fn install_command_execute(
    context: &PluginRunContext,
    bridge: &SidecarBridge,
) -> io::Result<()> {
    let bridge = bridge.clone();
    context
        .on(Listener::<SlashCommandBeforeSubmitEvent>::around(
            move |_, args: Arc<SlashCommandBeforeSubmitArgs>, next| {
                let bridge = bridge.clone();
                Box::pin(async move {
                    let content = next.run(args.clone()).await?;
                    let session_id = args.session_id.clone().unwrap_or_default();
                    // 先查监听者；为空时拉起单元后再查一次，避免首条命令因懒加载丢钩子。
                    let mut listens = bridge.listens_for_session(
                        "commands/execute",
                        HookPhase::Before,
                        &session_id,
                        hook_audience(&bridge),
                    );
                    if !listens && bridge.ensure_ready().await.is_ok() {
                        listens = bridge.listens_for_session(
                            "commands/execute",
                            HookPhase::Before,
                            &session_id,
                            hook_audience(&bridge),
                        );
                    }
                    if !listens {
                        return Ok(content);
                    }
                    // 命令已经展开成最终内容：把它作为单个文本片段预填给扩展，
                    // 扩展改写后拼回字符串。触发时机与旧 CodeAgent 一致，扩展因此能
                    // 读到并改写展开结果。进程级的 `cmdline.before_execute` 不是这个
                    // 钩子的挂点，它没有会话，也不针对 `/命令`。
                    let parts = json!([{ "type": "text", "text": content }]);
                    let data = json!({
                        "command": args.name,
                        "arguments": args.raw_args,
                        "parts": parts,
                    });
                    let Some(response) = invoke_hook(
                        &bridge,
                        "commands/execute",
                        HookPhase::Before,
                        data,
                        &session_id,
                        None,
                        DEFAULT_BUDGET_MS,
                    )
                    .await
                    else {
                        return Ok(content);
                    };
                    let mut view = json!({ "parts": [{ "type": "text", "text": content }] });
                    if apply_plugin_patches(
                        &mut view,
                        "commands/execute",
                        HookPhase::Before,
                        &response.plugins,
                    )
                    .is_err()
                    {
                        return Ok(content);
                    }
                    Ok(parts_to_text(view.pointer("/parts")).unwrap_or(content))
                })
            },
        ))
        .map_err(io::Error::other)?;
    Ok(())
}

/// 把扩展改写后的片段拼回提交内容。只取文本片段；没有文本片段时返回 `None`，
/// 由调用方保留处理程序给出的原内容。
fn parts_to_text(parts: Option<&Value>) -> Option<String> {
    let items = parts?.as_array()?;
    let texts = items
        .iter()
        .filter(|part| part.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|part| part.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>();
    if texts.is_empty() {
        // 显式的空数组表示清空内容；只剩非文本片段时保留原内容，避免把图片等
        // 片段当成"没有改写"而丢弃扩展的意图。
        if items.is_empty() {
            Some(String::new())
        } else {
            None
        }
    } else {
        Some(texts.join("\n"))
    }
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
        agent_telemetry::event!(Warn, "extension shell env patch was invalid");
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

/// 测试辅助：一次性安装 tool-before、tool-after 与 `permission.ask`。
#[cfg(test)]
pub(crate) async fn install_tool_hooks(
    context: &PluginRunContext,
    bridge: &SidecarBridge,
    scope: ScopeKey,
) -> io::Result<()> {
    install_tool_before(context, bridge, scope.clone()).await?;
    install_tool_after(context, bridge, scope.clone()).await?;
    install_permission_ask(context, bridge).await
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

// 调用标识来自外部输入。只在诊断边界采用与工具运行时相同的字符和长度限制。
fn diagnostic_id(id: &str) -> Option<&str> {
    let valid = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.');
    ((1..=128).contains(&id.len()) && id.bytes().all(valid)).then_some(id)
}

async fn tool_before_hook(
    hooks: &SidecarToolHooks,
    call: &ToolCall,
    caller: &ToolCallerReference,
    arguments: &Value,
    deadline: Instant,
) -> ToolHookDispatch {
    agent_telemetry::event!(
        Debug,
        "tool before hook dispatch",
        call_id = call.call_id.as_str()
    );
    tracing::debug!(
        target: LOG_TARGET,
        tool = %call.name.as_str(),
        call_id = diagnostic_id(call.call_id.as_str()),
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
    agent_telemetry::event!(
        Debug,
        "tool after hook dispatch",
        call_id = execution.call().call_id.as_str(),
    );
    tracing::debug!(
        target: LOG_TARGET,
        tool = %execution.call().name.as_str(),
        call_id = diagnostic_id(execution.call().call_id.as_str()),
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
    // 先应用顶层 metadata（null 表示清空），再让 /output/output 的对象形态覆盖。
    // 这样扩展改哪一层都能生效；两层同时改写时以更具体的对象形态为准。
    match view.pointer("/output/metadata") {
        Some(Value::Null) => draft.result.structured = None,
        Some(metadata) => draft.result.structured = Some(metadata.clone()),
        None => {}
    }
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
) -> io::Result<()> {
    let ask_bridge = bridge.clone();
    let audience = hook_audience(bridge);
    context
        .on(Listener::<ToolAskEvent>::around(move |_, request, next| {
            let bridge = ask_bridge.clone();
            Box::pin(async move {
                let input = Arc::new(request.input().clone());
                let session_id = input.execution().caller().session_id().as_str().to_owned();
                if let Err(detail) =
                    ensure_permission_manifests(&bridge, &session_id, audience).await
                {
                    return Ok(permission_unavailable(detail));
                }
                // 没有插件声明 permission.ask：交给后面的处理者（用户审批），不由扩展决定。
                if !bridge.listens_for_session(
                    PERMISSION_EVENT,
                    HookPhase::Decide,
                    &session_id,
                    audience,
                ) {
                    return next.run(request).await;
                }
                match permission_ask(&bridge, input).await {
                    // 扩展不裁决或路由后监听者消失：回退到正常用户审批，
                    // 与旧 CodeAgent 的 status='ask' 一致。
                    Ok(AskResolution::Unavailable) => next.run(request).await,
                    Ok(resolution) => Ok(resolution),
                    Err(_) => Err(CallbackError::new(
                        "extension permission hook cannot be replayed",
                    )),
                }
            })
        }))
        .map_err(io::Error::other)?;
    Ok(())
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
        // 路由之后监听者被卸载：交给后面的处理者。
        ToolHookDispatch::NoListener => return Ok(AskResolution::Unavailable),
        // 权限类监听者失败按拒绝处理。
        ToolHookDispatch::Failed(detail) => {
            return Ok(permission_unavailable(detail));
        }
    };
    match permission_decision(&response.plugins) {
        PreToolDecision::Allow => Ok(AskResolution::Allow),
        PreToolDecision::Deny { reason, .. } => Ok(AskResolution::Rejected { reason }),
        // 扩展不裁决：由调用方回退到用户审批。
        PreToolDecision::Ask { .. } | PreToolDecision::Deferred { .. } => {
            Ok(AskResolution::Unavailable)
        }
    }
}

async fn ensure_permission_manifests(
    bridge: &SidecarBridge,
    session_id: &str,
    audience: HookAudience,
) -> Result<(), String> {
    let security = bridge.has_security_plugins_for_session(session_id, audience);
    if !security && !bridge.has_plugins_without_manifest_for_session(session_id, audience) {
        return Ok(());
    }
    let ready = if bridge.has_security_plugins_without_manifest_for_session(session_id, audience) {
        bridge
            .ensure_security_plugins_ready_for_session(session_id, audience)
            .await
    } else {
        bridge.ensure_ready().await.map(|_| ())
    };
    match ready {
        Ok(()) if bridge.has_plugins_without_manifest_for_session(session_id, audience) => {
            Err("有扩展未上报清单，无法确认权限监听".to_owned())
        }
        Err(error)
            if security
                || bridge.listens_for_session(
                    PERMISSION_EVENT,
                    HookPhase::Decide,
                    session_id,
                    audience,
                ) =>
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

pub(crate) fn install_event_notify(
    context: &PluginRunContext,
    bridge: &SidecarBridge,
) -> io::Result<tokio::task::JoinHandle<()>> {
    let bus = context
        .get::<SseEventBusService>()
        .map_err(io::Error::other)?;
    let bridge = bridge.clone();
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
    let mut receiver = bus
        .call(|service, _| service.subscribe())
        .map_err(io::Error::other)?;
    Ok(tokio::spawn(async move {
        loop {
            match receiver.recv().await {
                Ok(event) => notify_server_event(&bridge, event).await,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(missed)) => {
                    agent_telemetry::event!(Warn, "extension public events lagged");
                    tracing::warn!(target: LOG_TARGET, missed, "extension public events lagged");
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    }))
}

async fn notify_server_event(bridge: &SidecarBridge, event: ServerEvent) {
    // 账本保存的是领域事件名（例如 agent-runtime/loop.llm_chunk_received）与业务载荷，
    // 而扩展只认契约登记的对外事件名（例如 message.part.delta）。SDK 的 SSE 输出
    // 已经在读侧做了这层翻译；扩展事件通路必须走同一套翻译，否则领域名会被
    // 契约校验判为未登记而丢弃。
    let mut envelope = core_contracts::sse_event::PublicEventEnvelope::new(
        event.id.clone(),
        event.event_type.clone(),
        event.created_at.clone(),
        event.payload.clone(),
    )
    .with_visibility(core_contracts::sse_event::EnvelopeVisibility::Public);
    // 部分对外事件（例如 permission.asked）的会话标识取自事件外层而不是载荷；
    // 漏掉它会让读侧翻译失败，回退成没有会话的原始载荷。
    if let Some(session_id) = &event.session_id {
        envelope = envelope.with_session_id(session_id.clone());
    }
    let (event_type, payload) =
        match codeagent_plugin_sdk_integration::plugin::sdk_event_adapter::adapt_public_event(
            &envelope,
        ) {
            Some(adapted) => adapted,
            None => {
                // 未适配的记录按原样转发，但要补上会话标识：会话路由只认载荷里的
                // sessionID，缺了它会话级 bridge 会直接丢弃这条事件。
                let mut payload = event.payload.clone();
                if let Some(session_id) = &event.session_id
                    && let Value::Object(map) = &mut payload
                {
                    map.entry("sessionID".to_owned())
                        .or_insert_with(|| Value::String(session_id.clone()));
                }
                (event.event_type.clone(), payload)
            }
        };
    let payload = match payload {
        Value::Object(map) => Some(map),
        Value::Null => None,
        other => Some(serde_json::Map::from_iter([("value".to_owned(), other)])),
    };
    let event = EventNotify {
        id: event.id,
        plugin_ids: None,
        r#type: event_type,
        timestamp: event.created_at,
        replayed: false,
        truncated: false,
        payload,
    };
    if let Err(error) = bridge.notify_event(event).await {
        agent_telemetry::event!(Warn, "extension public event notify failed");
        tracing::warn!(target: LOG_TARGET, { "error.type" = ?error.kind }, "extension public event notify failed");
    }
}

async fn notify(bridge: &SidecarBridge, event_type: &str, payload: Value) {
    let event = EventNotify {
        id: format!(
            "{}-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis(),
            event_type.replace('.', "-")
        ),
        plugin_ids: None,
        r#type: event_type.to_owned(),
        timestamp: now_timestamp(),
        replayed: false,
        truncated: false,
        payload: Some(payload_object(payload)),
    };
    if let Err(error) = bridge.notify_event(event).await {
        agent_telemetry::event!(Warn, "extension event notify failed");
        tracing::warn!({ "error.type" = ?error.kind }, "extension event notify failed");
    }
}

fn now_timestamp() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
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
            agent_telemetry::event!(Warn, "extension patch was skipped");
            tracing::warn!(
                event,
                phase = ?phase,
                "error.type" = if error.pinned_violation { "pinned_violation" } else { "invalid_patch" },
                "extension patch was skipped"
            );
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
        (deferred @ PreToolDecision::Deferred { .. }, _)
        | (_, deferred @ PreToolDecision::Deferred { .. }) => deferred,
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
