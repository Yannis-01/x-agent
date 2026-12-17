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
    ToolEnvironmentEvent, ToolExecutionState, ToolInputRewriteInput, ToolInvocationResult,
    ToolOutcome, ToolOutputDraft, ToolPolicyId, ToolResult, ToolResultEvent, ToolRuntimeError,
};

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
                        let hook = input
                            .deadline()
                            .checked_duration_since(Instant::now())
                            .and_then(|budget| {
                                hook_request(
                                    &engine,
                                    sessions.as_ref(),
                                    input.call(),
                                    input.caller(),
                                    input.arguments(),
                                    "PreToolUse",
                                    budget,
                                )
                            });
                        if let Some(hook) = hook {
                            let hook_session = hook.session_id.clone();
                            let batch = run_tool_hook(&engine, &hook).await;
                            if let Err(_error) =
                                engine.0.deliver_notification(&hook, batch.clone()).await
                            {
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
                        let hook = input
                            .deadline()
                            .checked_duration_since(Instant::now())
                            .and_then(|budget| {
                                hook_request(
                                    &engine,
                                    sessions.as_ref(),
                                    input.call(),
                                    input.caller(),
                                    input.effective_arguments(),
                                    "PreToolUse",
                                    budget,
                                )
                            });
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
            if let Some(hook) = execution
                .deadline()
                .checked_duration_since(Instant::now())
                .and_then(|budget| {
                    hook_request(
                        &engine,
                        sessions.as_ref(),
                        execution.call(),
                        execution.caller(),
                        execution.effective_arguments(),
                        "PermissionRequest",
                        budget,
                    )
                })
            {
                let session_id = hook.session_id.clone();
                let cwd = hook.cwd.to_string_lossy().into_owned();
                let batch = run_tool_hook(&engine, &hook).await;
                if let Err(_error) = engine.0.deliver_notification(&hook, batch.clone()).await {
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
        Ok(ToolOutcome::Completed(_) | ToolOutcome::Deferred { .. }) => return,
        // Claude: cancellation is reported through the interrupted tool result,
        // not by PostToolUseFailure. A before-start cancellation is likewise
        // outside the failure lifecycle.
        Err(ToolRuntimeError::Cancelled) => return,
        Err(error) => ("PostToolUseFailure", "error", json!(error.to_string())),
        Ok(ToolOutcome::Denied { reason, code })
            if auto_mode_permission_denied(reason, code.as_deref()) =>
        {
            ("PermissionDenied", "reason", json!(reason))
        }
        // Tool-specific and policy denials do not run PermissionDenied.
        Ok(ToolOutcome::Denied { .. }) => return,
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
        arguments,
        event,
        RESULT_HOOK_BUDGET,
    ) else {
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
        _ => tracing::warn!("hook.notification_delivery_failed"),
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
        Ok(Err(_)) => tracing::warn!("hook.session_settings_preparation_failed"),
        Err(_) => return HookBatchResult::default(),
    }
    let Some(remaining) = request.budget.checked_sub(started.elapsed()) else {
        return HookBatchResult::default();
    };
    request.budget = remaining;
    event_result(engine, request).await
}

fn hook_request(
    engine: &HooksHandle,
    sessions: Option<&ServiceRef<SessionService>>,
    call: &ToolCall,
    caller: &ToolCallerReference,
    arguments: &Value,
    event: &str,
    budget: Duration,
) -> Option<ExecuteCodeAgentHookRequest> {
    let session = caller.session_id();
    let cwd = match sessions {
        Some(sessions) => sessions
            .call(|service, _| service.api.get_cwd(session))
            .ok()?
            .ok()?,
        None => engine.0.session_cwd(session.as_str())?,
    };
    Some(ExecuteCodeAgentHookRequest {
        invocation_id: None,
        recheck: None,
        hook_name: event.into(),
        cwd,
        session_id: session.as_str().into(),
        input: json!({
            "tool_name": call.name.as_str(),
            "tool_use_id": call.call_id.as_str(),
            "tool_input": arguments,
            "agent_id": caller.agent_id().as_str(),
        }),
        managed: false,
        decision_only: false,
        budget,
        non_interactive: false,
    })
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
        Some(decision @ (HookDecision::Ask | HookDecision::Defer)) => PreToolDecision::Ask {
            reason: reason(decision, "Hook requires tool approval."),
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
        execution.effective_arguments(),
        if failure {
            "PostToolUseFailure"
        } else {
            "PostToolUse"
        },
        budget,
    );
    if let Some(request) = hook {
        let mut request = request;
        if failure {
            request.input["error"] = json!(draft.result.content);
            request.input["is_interrupt"] = json!(false);
        } else {
            request.input["tool_response"] = json!({
                "content": draft.result.content,
                "structured": draft.result.structured,
                "truncated": draft.result.truncated,
            });
        }
        let hook_session = input.execution().caller().session_id().to_string();
        let batch = run_tool_hook(engine, &request).await;
        if let Err(_error) = engine.0.deliver_notification(&request, batch.clone()).await {
            tracing::warn!("hook.notification_delivery_failed");
        }
        engine.0.pending_stops.record(&hook_session, &batch);
        if !failure && let Some(patch) = &batch.updated_tool_output {
            apply_tool_output_patch(&mut draft.result, patch);
        }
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

/// `updatedToolOutput` is a replacement, not a field-level patch. The object is
/// adapted to ToolResult; if it is an arbitrary tool payload with no known
/// fields, it becomes the structured value and the text result is cleared.
fn apply_tool_output_patch(result: &mut ToolResult, patch: &Value) {
    match patch {
        Value::String(content) => {
            *result = ToolResult {
                content: content.clone(),
                ..ToolResult::text("")
            };
        }
        Value::Object(fields) => {
            let mut replacement = ToolResult::text("");
            if let Some(Value::String(content)) = fields.get("content") {
                replacement.content = content.clone();
            }
            if let Some(structured) = fields.get("structured") {
                replacement.structured = (!structured.is_null()).then(|| structured.clone());
            }
            if let Some(Value::Bool(truncated)) = fields.get("truncated") {
                replacement.truncated = *truncated;
            }
            if let Some(Value::Bool(is_error)) =
                fields.get("isError").or_else(|| fields.get("is_error"))
            {
                replacement.is_error = *is_error;
            }
            if replacement.structured.is_none() && !fields.contains_key("content") {
                replacement.structured = Some(patch.clone());
            }
            *result = replacement;
        }
        _ => {}
    }
}

fn restrict(downstream: PreToolDecision, hook: PreToolDecision) -> PreToolDecision {
    match (downstream, hook) {
        (denied @ PreToolDecision::Deny { .. }, _) | (_, denied @ PreToolDecision::Deny { .. }) => {
            denied
        }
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
