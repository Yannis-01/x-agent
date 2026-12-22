use super::event_result;
use crate::hooks::HooksHandle;
use codeagent_plugin_tool_runtime::{
    ToolAfterPolicyConfig, ToolAfterPolicyPlugin, ToolInputRewriterConfig, ToolInputRewriterPlugin,
};
use context_management_contracts::session::service::SessionService;
use cordis_plugin_sdk::{Listener, ListenerOptions, PluginRunContext, ServiceRef};
use hook_management_contracts::{ExecuteCodeAgentHookRequest, HookBatchResult, HookDecision};
use permission_contracts::ApplyPermissionUpdates;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tool_execution_contracts::{
    AskResolution, PreToolDecision, ScopeKey, ToolAfterInput, ToolAskEvent, ToolBeforeEvent,
    ToolCall, ToolCallOrigin, ToolCallerReference, ToolEnvironmentContribution,
    ToolEnvironmentEvent, ToolExecutionState, ToolInputRewriteInput, ToolInvocationRegistration,
    ToolInvocationResult, ToolOutcome, ToolOutputDraft, ToolPolicyId, ToolResult, ToolResultEvent,
    ToolRuntimeError,
};

use super::session::{inject_subagent_identity, session_is_subagent};

const RESULT_HOOK_BUDGET: Duration = Duration::from_secs(30);

const MAX_PENDING_DECISIONS: usize = 4096;

/// Registers the session environment as one contributor to `tool.environment`.
/// It adds the environment the session's hooks accumulated; the waterfall
/// merges it with what other plugins contributed.
pub(super) fn register_environment(ctx: &PluginRunContext, engine: HooksHandle) -> io::Result<()> {
    ctx.on(
        Listener::<ToolEnvironmentEvent>::around(move |_, request, next| {
            let engine = engine.clone();
            Box::pin(async move {
                let collected = next.run(request.clone()).await?;
                let mut contribution = ToolEnvironmentContribution::new();
                let session = request.input().caller().session_id().as_str();
                for (name, value) in engine.0.session_environment(session) {
                    contribution = contribution.set(name, value);
                }
                Ok(contribution.over(&collected))
            })
        })
        .options(ListenerOptions::global()),
    )
    .map(|_| ())
    .map_err(io::Error::other)
}

struct PendingDecision {
    // Keep the producer's Arc<ToolCall> alive until its address can no longer be looked up.
    input: Arc<ToolInputRewriteInput>,
    decision: PreToolDecision,
}

type PendingDecisions = Arc<Mutex<HashMap<CallKey, PendingDecision>>>;

#[derive(Clone, Eq, Hash, PartialEq)]
struct CallKey {
    call_address: usize,
    session: String,
    request: String,
    trace: String,
    deadline: Instant,
}

impl CallKey {
    fn new(call: &ToolCall, caller: &ToolCallerReference, origin: &ToolCallOrigin) -> Self {
        Self {
            // Runtime passes the same Arc<ToolCall> through rewrite, policy and completion.
            call_address: std::ptr::from_ref(call).addr(),
            session: caller.session_id().as_str().into(),
            request: origin.request_id().as_str().into(),
            trace: origin.trace_id().as_str().into(),
            deadline: origin.deadline(),
        }
    }
}

pub(super) async fn register(
    ctx: &PluginRunContext,
    engine: &HooksHandle,
    scope: Option<ScopeKey>,
) -> io::Result<()> {
    let sessions = ctx.get::<SessionService>().ok();
    let pending = PendingDecisions::default();
    let retiring = pending.clone();
    ctx.defer("hooks.tool-decisions", move || async move {
        retiring
            .lock()
            .map_err(|_| io::Error::other("hook tool decisions poisoned"))?
            .clear();
        Ok::<_, io::Error>(())
    })
    .map_err(io::Error::other)?;
    register_environment(ctx, engine.clone())?;
    if let Some(scope) = scope {
        let engine = engine.clone();
        let sessions = sessions.clone();
        let pending = pending.clone();
        let after_engine = engine.clone();
        let after_sessions = sessions.clone();
        ToolInputRewriterPlugin::install_owned(
            ctx.clone(),
            &ToolInputRewriterConfig {
                scope: scope.clone(),
                priority: i64::MAX,
                rewriter: Arc::new(move |input| {
                    let engine = engine.clone();
                    let sessions = sessions.clone();
                    let pending = pending.clone();
                    Box::pin(async move {
                        let mut arguments = input.arguments().clone();
                        let hook = if let Some(budget) =
                            input.deadline().checked_duration_since(Instant::now())
                        {
                            hook_request(
                                &engine,
                                sessions.as_ref(),
                                input.call(),
                                input.caller(),
                                Some(input.registration()),
                                input.arguments(),
                                "PreToolUse",
                                budget,
                            )
                            .await
                        } else {
                            None
                        };
                        if let Some(hook) = hook {
                            let hook_session = hook.session_id.clone();
                            let batch = run_tool_hook(&engine, &hook).await;
                            if let Err(_error) =
                                engine.0.deliver_notification(&hook, batch.clone()).await
                            {
                                agent_telemetry::event!(Warn, "hook.notification_delivery_failed");
                                tracing::warn!("hook.notification_delivery_failed");
                            }
                            engine.0.pending_stops.record(&hook_session, &batch);
                            if let Some(patch) = &batch.updated_input {
                                // updatedInput replaces the whole tool input object.
                                arguments = patch.clone();
                            }
                            let key = CallKey::new(input.call(), input.caller(), input.origin());
                            engine.0.hook_contexts.record(
                                &hook_session,
                                "PreToolUse",
                                &batch.additional_contexts,
                            );
                            let mut entries =
                                pending.lock().map_err(|_| ToolRuntimeError::Unavailable)?;
                            let now = Instant::now();
                            entries.retain(|key, entry| {
                                key.deadline > now && !entry.input.cancellation().is_cancelled()
                            });
                            if now >= key.deadline {
                                return Err(ToolRuntimeError::Timeout);
                            }
                            if entries.len() >= MAX_PENDING_DECISIONS && !entries.contains_key(&key)
                            {
                                return Err(ToolRuntimeError::Unavailable);
                            }
                            if input.cancellation().is_cancelled() {
                                return Err(ToolRuntimeError::Cancelled);
                            }
                            entries
                                .try_reserve(1)
                                .map_err(|_| ToolRuntimeError::Unavailable)?;
                            entries.insert(
                                key,
                                PendingDecision {
                                    input,
                                    decision: before_decision(&batch),
                                },
                            );
                        }
                        Ok(arguments)
                    })
                }),
            },
        )
        .await
        .map_err(io::Error::other)?;
        ctx.plugin(
            ToolAfterPolicyPlugin,
            ToolAfterPolicyConfig {
                id: ToolPolicyId::new(),
                scope,
                priority: i64::MAX,
                handler: Arc::new(move |input: Arc<ToolAfterInput>, draft: ToolOutputDraft| {
                    let engine = after_engine.clone();
                    let sessions = after_sessions.clone();
                    Box::pin(async move {
                        tool_after_handler(&engine, sessions.as_ref(), input, draft).await
                    })
                }),
            },
        )
        .await
        .map_err(io::Error::other)?;
    }
    let before = engine.clone();
    let before_pending = pending.clone();
    let before_sessions = sessions.clone();
    ctx.on(
        Listener::<ToolBeforeEvent>::around(move |_, request, next| {
            let engine = before.clone();
            let sessions = before_sessions.clone();
            let pending = before_pending.clone();
            Box::pin(async move {
                let input = request.input();
                let key = CallKey::new(input.call(), input.caller(), input.origin());
                let recorded = {
                    let mut entries = pending.lock().map_err(|_| {
                        cordis_plugin_sdk::CallbackError::new("hook tool decisions poisoned")
                    })?;
                    let recorded = entries.remove(&key);
                    let now = Instant::now();
                    entries.retain(|key, entry| {
                        key.deadline > now && !entry.input.cancellation().is_cancelled()
                    });
                    recorded
                };
                let decision = match recorded {
                    Some(recorded) => recorded.decision,
                    None => {
                        let hook = if let Some(budget) =
                            input.deadline().checked_duration_since(Instant::now())
                        {
                            hook_request(
                                &engine,
                                sessions.as_ref(),
                                input.call(),
                                input.caller(),
                                Some(input.registration()),
                                input.effective_arguments(),
                                "PreToolUse",
                                budget,
                            )
                            .await
                        } else {
                            None
                        };
                        match hook {
                            Some(hook) => {
                                let batch = run_tool_hook(&engine, &hook).await;
                                engine.0.hook_contexts.record(
                                    &hook.session_id,
                                    "PreToolUse",
                                    &batch.additional_contexts,
                                );
                                before_decision(&batch)
                            }
                            None => PreToolDecision::Allow,
                        }
                    }
                };
                match next.run(request).await {
                    Ok(downstream) => Ok(restrict(downstream, decision)),
                    Err(_) if matches!(decision, PreToolDecision::Deny { .. }) => Ok(decision),
                    Err(error) => Err(error),
                }
            })
        })
        .options(ListenerOptions::global().prepend()),
    )
    .map_err(io::Error::other)?;

    register_permission_request(
        ctx,
        engine,
        sessions.clone(),
        ctx.get::<permission_contracts::PermissionUpdatesApplierService>()
            .ok(),
    )?;
    let after = engine.clone();
    // The final notification also covers governance fallback and execution exceptions.
    ctx.on(Listener::<ToolResultEvent>::observer(move |_, notice| {
        let engine = after.clone();
        let sessions = sessions.clone();
        let pending = pending.clone();
        async move {
            let call = std::ptr::from_ref(notice.result.call()).addr();
            let session = notice.result.caller().session_id().as_str();
            pending
                .lock()
                .map_err(|_| cordis_plugin_sdk::CallbackError::new("hook tool decisions poisoned"))?
                .retain(|key, _| key.call_address != call || key.session != session);
            handle_result(&engine, sessions.as_ref(), &notice.result).await;
            Ok(())
        }
    })
    .options(ListenerOptions::global()))
        .map_err(io::Error::other)?;
    Ok(())
}

fn register_permission_request(
    ctx: &PluginRunContext,
    engine: &HooksHandle,
    sessions: Option<ServiceRef<SessionService>>,
    applier: Option<ServiceRef<permission_contracts::PermissionUpdatesApplierService>>,
) -> io::Result<()> {
    let engine = engine.clone();
    ctx.on(Listener::<ToolAskEvent>::around(move |_, request, next| {
        let engine = engine.clone();
        let sessions = sessions.clone();
        let applier = applier.clone();
        Box::pin(async move {
            let execution = request.input().execution();
            let hook =
                if let Some(budget) = execution.deadline().checked_duration_since(Instant::now()) {
                    hook_request(
                        &engine,
                        sessions.as_ref(),
                        execution.call(),
                        execution.caller(),
                        Some(execution.registration()),
                        execution.effective_arguments(),
                        "PermissionRequest",
                        budget,
                    )
                    .await
                } else {
                    None
                };
            if let Some(hook) = hook {
                let session_id = hook.session_id.clone();
                let cwd = hook.cwd.to_string_lossy().into_owned();
                let batch = run_tool_hook(&engine, &hook).await;
                if let Err(_error) = engine.0.deliver_notification(&hook, batch.clone()).await {
                    agent_telemetry::event!(Warn, "hook.notification_delivery_failed");
                    tracing::warn!("hook.notification_delivery_failed");
                }
                engine.0.pending_stops.record(&session_id, &batch);
                engine.0.hook_contexts.record(
                    &session_id,
                    "PermissionRequest",
                    &batch.additional_contexts,
                );
                match permission_verdict(&batch) {
                    PermissionVerdict::Reject(reason) => {
                        return Ok(AskResolution::Rejected { reason });
                    }
                    PermissionVerdict::Approve => {
                        if let Some(applier) = applier.as_ref() {
                            for result in &batch.results {
                                if let Some(updates) = &result.permission_updates {
                                    let applier = applier.clone();
                                    let session_id = session_id.clone();
                                    let cwd = cwd.clone();
                                    let updates = updates.clone();
                                    let outcome = applier
                                        .call_async(move |service, _| async move {
                                            service
                                                .apply_permission_updates(
                                                    &session_id,
                                                    &cwd,
                                                    &updates,
                                                )
                                                .await
                                        })
                                        .await;
                                    if !matches!(outcome, Ok(Ok(()))) {
                                        agent_telemetry::event!(
                                            Warn,
                                            "hook.permissions_not_persisted",
                                        );
                                        tracing::warn!("hook.permissions_not_persisted");
                                    }
                                }
                            }
                        }
                        // 钩子明确允许：不创建待审批请求，直接短路审批链。
                        return Ok(AskResolution::Allow);
                    }
                    // 没有钩子意见、要求询问或推迟：交回权限判断。
                    PermissionVerdict::Continue => {}
                }
            }
            next.run(request).await
        })
    })
    .options(ListenerOptions::global().prepend()))
        .map_err(io::Error::other)?;
    Ok(())
}

async fn handle_result(
    engine: &HooksHandle,
    sessions: Option<&ServiceRef<SessionService>>,
    result: &ToolInvocationResult,
) {
    if result.execution() == ToolExecutionState::NotStarted
        && !matches!(result.outcome(), Ok(ToolOutcome::Denied { .. }))
    {
        return;
    }
    let (event, field, value) = match result.outcome() {
        // PostToolUse / PostToolUseFailure 均在 tool.execute.after 出口同步执行
        // （见 tool_after_handler），observer 不再重复触发。
        Ok(ToolOutcome::Completed(_)) => return,
        // 工具体没有启动，defer 不是成功或失败。
        Ok(ToolOutcome::Deferred { .. }) => return,
        // Claude: cancellation is reported through the interrupted tool result,
        // not by PostToolUseFailure. A before-start cancellation is likewise
        // outside the failure lifecycle.
        Err(ToolRuntimeError::Cancelled) => return,
        Err(error) => ("PostToolUseFailure", "error", json!(error.to_string())),
        // 3.x 只对 auto-mode 分类器拒绝触发 PermissionDenied；规则拒绝、
        // 用户拒绝等走各自的失败生命周期，不触发该钩子。
        Ok(ToolOutcome::Denied { reason, code }) => {
            if !auto_mode_permission_denied(&reason, code.as_deref()) {
                return;
            }
            ("PermissionDenied", "reason", json!(reason))
        }
    };
    let arguments = result
        .effective_arguments()
        .unwrap_or(&result.call().arguments);
    let interrupted = matches!(result.outcome(), Err(ToolRuntimeError::Cancelled));
    let denial_code = match result.outcome() {
        Ok(ToolOutcome::Denied { code, .. }) => code.as_deref(),
        _ => None,
    };
    let Some(mut request) = hook_request(
        engine,
        sessions,
        result.call(),
        result.caller(),
        result.registration(),
        arguments,
        event,
        RESULT_HOOK_BUDGET,
    )
    .await
    else {
        return;
    };
    request.input[field] = value;
    if event == "PostToolUseFailure" {
        request.input["is_interrupt"] = json!(interrupted);
    }
    let session = request.session_id.as_str().to_owned();
    if event == "PermissionDenied" {
        let batch = run_tool_hook(engine, &request).await;
        if let Err(_error) = engine.0.deliver_notification(&request, batch.clone()).await {
            agent_telemetry::event!(Warn, "hook.notification_delivery_failed");
            tracing::warn!("hook.notification_delivery_failed");
        }
        if permission_denial_allows_retry(
            request.input["reason"].as_str().unwrap_or_default(),
            denial_code,
        ) {
            engine
                .0
                .hook_contexts
                .record(&session, "PermissionDenied", &batch.additional_contexts);
        }
        return;
    }
    let delivered = tokio::time::timeout(RESULT_HOOK_BUDGET, async {
        let mut batch = run_tool_hook(engine, &request.clone()).await;
        let extra = batch.additional_contexts.clone();
        for effect in &mut batch.results {
            // STUB(Loop still needs a real tool outcome and an ordered context consumer.
            // The existing host delivery port receives the session-facing text effects.)
            *effect = hook_management_contracts::HookResult {
                hook_id: std::mem::take(&mut effect.hook_id),
                origin_id: std::mem::take(&mut effect.origin_id),
                provenance: effect.provenance.take(),
                succeeded: effect.succeeded,
                additional_context: effect.additional_context.take(),
                system_message: effect.system_message.take(),
                context_artifact: effect.context_artifact.take(),
                ..Default::default()
            };
        }
        let deliver = engine.0.deliver_notification(&request, batch).await;
        (deliver, extra)
    })
    .await;
    match delivered {
        Ok((Ok(()), extra)) => {
            engine.0.hook_contexts.record(&session, event, &extra);
        }
        _ => {
            agent_telemetry::event!(Warn, "hook.notification_delivery_failed");
            tracing::warn!("hook.notification_delivery_failed")
        }
    }
}

/// Claude only treats auto-mode classifier denials as PermissionDenied. Rule
/// denials, user refusals, and tool-specific denials have their own lifecycles.
/// 按稳定分类码判定；旧结果没有分类码时退回原因文本，避免升级期间漏掉事件。
fn auto_mode_permission_denied(reason: &str, code: Option<&str>) -> bool {
    match code {
        Some(code) => permission_contracts::denial_code::is_auto_classifier(Some(code)),
        None => {
            reason == "auto mode classifier denied the operation"
                || reason == "auto mode classifier unavailable: write operation denied"
        }
    }
}

/// Claude suppresses the retry hint when the classifier could not produce a
/// verdict; only an explicit classifier denial may invite a retry.
fn permission_denial_allows_retry(reason: &str, code: Option<&str>) -> bool {
    match code {
        Some(code) => code == permission_contracts::denial_code::AUTO_CLASSIFIER,
        None => reason == "auto mode classifier denied the operation",
    }
}

async fn run_tool_hook(
    engine: &HooksHandle,
    request: &ExecuteCodeAgentHookRequest,
) -> HookBatchResult {
    let mut request = request.clone();
    let started = Instant::now();
    let preparation = engine
        .0
        .prepare_settings(Some(&request.session_id), &request.cwd, false);
    match tokio::time::timeout(request.budget, preparation).await {
        Ok(Ok(())) => {}
        Ok(Err(_)) => {
            agent_telemetry::event!(Warn, "hook.session_settings_preparation_failed");
            tracing::warn!("hook.session_settings_preparation_failed")
        }
        Err(_) => return HookBatchResult::default(),
    }
    let Some(remaining) = request.budget.checked_sub(started.elapsed()) else {
        return HookBatchResult::default();
    };
    request.budget = remaining;
    event_result(engine, request).await
}

async fn hook_request(
    engine: &HooksHandle,
    sessions: Option<&ServiceRef<SessionService>>,
    call: &ToolCall,
    caller: &ToolCallerReference,
    registration: Option<&ToolInvocationRegistration>,
    arguments: &Value,
    event: &str,
    budget: Duration,
) -> Option<ExecuteCodeAgentHookRequest> {
    let session = caller.session_id();
    let cwd = match sessions {
        Some(sessions) => sessions
            .call(|service, _| service.api.get_cwd(session))
            .ok()
            .and_then(Result::ok),
        None => None,
    }
    .or_else(|| engine.0.session_cwd(session.as_str()))?;
    let mut input = json!({
        "tool_name": call.name.as_str(),
        "tool_use_id": call.call_id.as_str(),
        "tool_input": arguments,
        "agent_id": caller.agent_id().as_str(),
    });
    // 3.x hooks 把内置子代理类型写作 general；新版默认名是 general-purpose。
    if call.name.as_str() == "Agent"
        && input["tool_input"]
            .get("subagent_type")
            .and_then(Value::as_str)
            == Some("general-purpose")
    {
        input["tool_input"]["subagent_type"] = Value::String("general".to_owned());
    }
    let is_subagent = session_is_subagent(sessions, session.as_str()).await;
    inject_subagent_identity(&mut input, is_subagent);
    if let Some(server) = mcp_server(registration) {
        input["mcp_server"] = server;
    }
    Some(ExecuteCodeAgentHookRequest {
        invocation_id: None,
        recheck: None,
        hook_name: event.into(),
        cwd,
        session_id: session.as_str().into(),
        input,
        managed: false,
        decision_only: false,
        budget,
        non_interactive: false,
    })
}

/// Parse the MCP server provenance from a tool registration source.
fn mcp_server(registration: Option<&ToolInvocationRegistration>) -> Option<Value> {
    let source = registration?.source().as_str();
    let rest = source.strip_prefix("mcp/")?;
    let mut parts = rest.splitn(2, '/');
    let scope = parts.next()?;
    let rest = parts.next()?;
    let (server, _tool) = rest.rsplit_once('/')?;
    Some(json!({
        "name": decode_source_segment(server),
        "source": scope,
    }))
}

/// Decode a percent-encoded registration-source segment.
fn decode_source_segment(segment: &str) -> String {
    let mut bytes = Vec::new();
    let mut chars = segment.bytes();
    while let Some(byte) = chars.next() {
        if byte != b'%' {
            bytes.push(byte);
            continue;
        }
        let mut hex = String::new();
        for _ in 0..2 {
            if let Some(next) = chars.next() {
                hex.push(next as char);
            }
        }
        let decoded = u8::from_str_radix(&hex, 16).unwrap_or(byte);
        bytes.push(decoded);
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn before_decision(batch: &HookBatchResult) -> PreToolDecision {
    let reason = |decision, fallback: &str| {
        batch
            .results
            .iter()
            .find(|result| result.decision == Some(decision))
            .and_then(|result| result.reason.clone())
            .unwrap_or_else(|| fallback.into())
    };
    match batch.decision {
        Some(HookDecision::Deny) => PreToolDecision::Deny {
            reason: reason(HookDecision::Deny, "Hook denied the tool call."),
            code: None,
        },
        Some(HookDecision::Ask) => PreToolDecision::Ask {
            reason: reason(HookDecision::Ask, "Hook requires tool approval."),
        },
        Some(HookDecision::Defer) => PreToolDecision::Deferred {
            reason: reason(HookDecision::Defer, "Hook deferred the tool call."),
        },
        _ if batch.stop_loop => PreToolDecision::Deny {
            reason: batch
                .results
                .iter()
                .find_map(|result| result.stop_reason.clone())
                .or_else(|| {
                    batch
                        .results
                        .iter()
                        .find_map(|result| result.reason.clone())
                })
                .unwrap_or_else(|| "Execution stopped by PreToolUse hook.".into()),
            code: None,
        },
        _ => PreToolDecision::Allow,
    }
}

/// PermissionRequest 的处置结论。
pub(super) enum PermissionVerdict {
    /// 钩子明确拒绝：直接拒绝这次询问。
    Reject(String),
    /// 钩子明确允许：程序化批准，短路审批链。
    Approve,
    /// 没有钩子意见或钩子要求询问/推迟：交回权限判断。
    Continue,
}

/// 只把钩子**明确**给出的意见当成结论：拒绝即拒绝、允许才短路；
/// 没有配置钩子、钩子没给意见时保持交给权限判断，避免默认放行。
pub(super) fn permission_verdict(batch: &HookBatchResult) -> PermissionVerdict {
    match batch.decision {
        Some(HookDecision::Deny) => PermissionVerdict::Reject(
            batch
                .results
                .iter()
                .find(|result| result.decision == Some(HookDecision::Deny))
                .and_then(|result| result.reason.clone())
                .unwrap_or_else(|| "Hook denied the tool call.".into()),
        ),
        Some(HookDecision::Allow) => PermissionVerdict::Approve,
        _ => PermissionVerdict::Continue,
    }
}

#[cfg(test)]
#[path = "../../tests/unit/plugin/tool_runtime.rs"]
mod tests;

/// `tool.execute.after` 出口：产出路径同步执行 PostToolUse（可应用 updatedToolOutput），
/// 失败结果同步执行 PostToolUseFailure；两者的 additionalContext
/// 与阻断理由以 system-reminder 并入结果文本，同轮进模型。
async fn tool_after_handler(
    engine: &HooksHandle,
    sessions: Option<&ServiceRef<SessionService>>,
    input: Arc<ToolAfterInput>,
    mut draft: ToolOutputDraft,
) -> Result<ToolOutputDraft, ToolRuntimeError> {
    let execution = input.execution();
    let mut reminders = Vec::new();
    // Claude does not run PostToolUseFailure for a cancelled call; the result
    // observer handles context delivery and lifecycle cleanup.
    if execution.cancellation().is_cancelled() {
        return Ok(draft);
    }
    let failure = draft.result.is_error;
    let budget = input
        .governance_deadline()
        .checked_duration_since(Instant::now())
        .map(|remaining| remaining.min(RESULT_HOOK_BUDGET))
        .unwrap_or(RESULT_HOOK_BUDGET);
    let hook = hook_request(
        engine,
        sessions,
        execution.call(),
        execution.caller(),
        Some(execution.registration()),
        execution.effective_arguments(),
        if failure {
            "PostToolUseFailure"
        } else {
            "PostToolUse"
        },
        budget,
    )
    .await;
    if let Some(request) = hook {
        let mut request = request;
        if let Some(duration) = input.duration_ms() {
            request.input["duration_ms"] = json!(duration);
        }
        if failure {
            request.input["error"] = json!(draft.result.content);
            request.input["is_interrupt"] = json!(false);
        } else {
            request.input["tool_response"] = tool_response(&draft.result);
        }
        let hook_session = input.execution().caller().session_id().to_string();
        let batch = run_tool_hook(engine, &request).await;
        if !failure {
            apply_output_replacement(&mut draft.result, &batch, execution.call().name.as_str());
        }
        if let Err(_error) = engine.0.deliver_notification(&request, batch.clone()).await {
            agent_telemetry::event!(Warn, "hook.notification_delivery_failed");
            tracing::warn!("hook.notification_delivery_failed");
        }
        engine.0.pending_stops.record(&hook_session, &batch);
        engine.0.hook_contexts.record(
            &hook_session,
            if failure {
                "PostToolUseFailure"
            } else {
                "PostToolUse"
            },
            &batch.additional_contexts,
        );
        reminders.extend(batch.blocking_errors.iter().cloned());
    }
    if !reminders.is_empty() {
        if !draft.result.content.is_empty() {
            draft.result.content.push_str("\n\n");
        }
        // 与参考实现一致：hook 上下文以 <system-reminder> 包裹并入 tool_result 轮，
        // 让模型按系统级提醒而非工具输出里的指令对待，避免被当作提示词注入拒绝。
        draft.result.content.push_str(&format!(
            "<system-reminder>\n{}\n</system-reminder>",
            reminders.join("\n\n")
        ));
    }
    Ok(draft)
}

/// 选出本次工具调用适用的输出替换值。
///
/// 两个来源的取值范围不同：
/// - `updatedToolOutput`：替换任意工具的输出；
/// - `updatedMCPToolOutput`：只替换 MCP 工具的输出。
///
/// 两者同时出现时用 `updatedToolOutput`：Claude Code 明确建议优先用它，
/// 因为它对内置工具同样有效。
fn pick_output_replacement<'a>(batch: &'a HookBatchResult, tool_name: &str) -> Option<&'a Value> {
    if let Some(value) = &batch.updated_tool_output {
        return Some(value);
    }
    if is_mcp_tool(tool_name) {
        return batch.updated_mcp_tool_output.as_ref();
    }
    None
}

/// MCP 工具由 MCP 插件以 `mcp__<服务器>__<工具>` 登记（名字超长时截断并追加稳定哈希，
/// 前缀保留）。旧 CodeAgent 的 `isMcpTool` 用的是同一个前缀判定。
fn is_mcp_tool(tool_name: &str) -> bool {
    tool_name.starts_with("mcp__")
}

/// 组装 PostToolUse 的 `tool_response`。
///
/// Core 的工具产物统一是 `{content, structured, truncated}`，但旧 CodeAgent 与
/// Claude Code 的 Bash 类工具产物是 `{stdout, stderr, interrupted}`，脚本按这三个字段
/// 判断命令是否成功。这里保留 Core 的字段，同时补上这三个兼容字段：命令类工具取结构化
/// 产物里的真实标准输出与标准错误，其他工具用模型可见文本充当标准输出。
fn tool_response(result: &ToolResult) -> serde_json::Value {
    let structured = result.structured.as_ref();
    let stdout = structured
        .and_then(|value| value.get("stdout"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| result.content.clone());
    let stderr = structured
        .and_then(|value| value.get("stderr"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let interrupted = structured
        .and_then(|value| value.get("cancelled"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    json!({
        "content": result.content,
        "structured": result.structured,
        "truncated": result.truncated,
        "stdout": stdout,
        "stderr": stderr,
        "interrupted": interrupted,
    })
}

/// 把钩子给出的替换值渲染成模型可见的输出。
///
/// 钩子拿到的是 Core 给它的 `tool_response`（`{content, structured, truncated}`），
/// Claude Code 则要求替换值"与工具的输出结构相匹配"（例如 Bash 的
/// `{stdout, stderr, interrupted, isImage}`）。两种写法都要能用。
///
/// 替换只改模型看到的内容：工具已经执行完，它的结构化产物、截断标记和错误状态
/// 是既成事实，除非替换值显式给出，否则原样保留——这既符合 Claude Code
/// "updatedToolOutput 只会改变 Claude 看到的内容"，也避免抹掉文件历史依赖的
/// 编辑前镜像。
///
/// 任何情况下都不能把模型可见输出清空：清空等于吞掉工具结果，模型只会看到空串。
fn apply_tool_output_patch(result: &mut ToolResult, patch: &Value) -> Option<&'static str> {
    match patch {
        Value::String(content) => {
            result.content = content.clone();
            None
        }
        Value::Array(blocks) => {
            // Claude Code 允许 MCP 工具用内容块数组替换输出（`[{"type":"text",…}]`），
            // 旧 CodeAgent 的 MCP 产物也带内容块数组。模型只看文本，取出文本块。
            match content_blocks_text(blocks) {
                Some(text) => {
                    result.content = text;
                    None
                }
                None => {
                    result.content = serde_json::to_string(patch).unwrap_or_default();
                    Some("hook.output_shape_unknown")
                }
            }
        }
        Value::Object(fields) => {
            let text = fields
                .get("content")
                .and_then(content_text)
                .or_else(|| shell_output_text(fields));
            let understood = text.is_some()
                || fields.contains_key("structured")
                || fields.contains_key("truncated")
                || fields.contains_key("isError")
                || fields.contains_key("is_error");
            result.content =
                text.unwrap_or_else(|| serde_json::to_string(fields).unwrap_or_default());
            if let Some(structured) = fields.get("structured") {
                result.structured = (!structured.is_null()).then(|| structured.clone());
            }
            if let Some(Value::Bool(truncated)) = fields.get("truncated") {
                result.truncated = *truncated;
            }
            if let Some(Value::Bool(is_error)) =
                fields.get("isError").or_else(|| fields.get("is_error"))
            {
                result.is_error = *is_error;
            }
            if !understood {
                // 形状不认识：模型看到替换值的 JSON，工具结果没有被吞掉。
                return Some("hook.output_shape_unknown");
            }
            None
        }
        _ => Some("hook.output_shape_unknown"),
    }
}

/// 取替换值里的模型可见文本。
///
/// 文本可以直接是字符串；也可以是内容块数组（Claude Code 的 MCP 写法和旧 CodeAgent
/// 的 MCP 产物都是这种形状），此时取出其中的文本块。
fn content_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Array(blocks) => content_blocks_text(blocks),
        _ => None,
    }
}

/// 把内容块数组拼成模型可见文本；没有文本块时返回 `None`。
fn content_blocks_text(blocks: &[Value]) -> Option<String> {
    let mut text = String::new();
    let mut found = false;
    for block in blocks {
        let Some(fields) = block.as_object() else {
            continue;
        };
        if fields.get("type").and_then(Value::as_str) != Some("text") {
            continue;
        }
        let Some(part) = fields.get("text").and_then(Value::as_str) else {
            continue;
        };
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(part);
        found = true;
    }
    found.then_some(text)
}

/// Claude Code 的 Bash 输出结构是 `{stdout, stderr, interrupted, isImage}`；
/// Core 的 shell 工具产物同样是 `stdout`/`stderr`。命中时拼成模型可见文本。
fn shell_output_text(fields: &serde_json::Map<String, Value>) -> Option<String> {
    let stdout = fields.get("stdout").and_then(Value::as_str);
    let stderr = fields.get("stderr").and_then(Value::as_str);
    if stdout.is_none() && stderr.is_none() {
        return None;
    }
    let mut text = stdout.unwrap_or_default().to_owned();
    if let Some(stderr) = stderr.filter(|text| !text.is_empty()) {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(stderr);
    }
    Some(text)
}

/// 选出替换值并写入模型可见结果。作用域不同的两个字段在这里分流。
fn apply_output_replacement(result: &mut ToolResult, batch: &HookBatchResult, tool_name: &str) {
    if let Some(patch) = pick_output_replacement(batch, tool_name) {
        if apply_tool_output_patch(result, patch).is_some() {
            // 替换发生在钩子批次发出之后，诊断进不了批次输出，只能记告警。
            agent_telemetry::event!(Warn, "hook.output_shape_unknown");
            tracing::warn!("hook.output_shape_unknown");
        }
    }
}

fn restrict(downstream: PreToolDecision, hook: PreToolDecision) -> PreToolDecision {
    match (downstream, hook) {
        (denied @ PreToolDecision::Deny { .. }, _) | (_, denied @ PreToolDecision::Deny { .. }) => {
            denied
        }
        (deferred @ PreToolDecision::Deferred { .. }, _)
        | (_, deferred @ PreToolDecision::Deferred { .. }) => deferred,
        (PreToolDecision::Ask { reason: downstream }, PreToolDecision::Ask { reason: hook })
            if downstream != hook =>
        {
            PreToolDecision::Ask {
                reason: format!("{hook}\n{downstream}"),
            }
        }
        (ask @ PreToolDecision::Ask { .. }, _) | (_, ask @ PreToolDecision::Ask { .. }) => ask,
        _ => PreToolDecision::Allow,
    }
}
