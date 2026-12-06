use super::event_result;
use crate::hooks::HooksHandle;
use codeagent_plugin_tool_runtime::{ToolInputRewriterConfig, ToolInputRewriterPlugin};
use context_management_contracts::session::service::SessionService;
use cordis_plugin_sdk::{Listener, ListenerOptions, PluginRunContext, ServiceRef};
use hook_management_contracts::{ExecuteCodeAgentHookRequest, HookBatchResult, HookDecision};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tool_execution_contracts::{
    AskResolution, PreToolDecision, ScopeKey, ToolAskEvent, ToolBeforeEvent, ToolCall,
    ToolCallOrigin, ToolCallerReference, ToolExecutionState, ToolInputRewriteInput,
    ToolInvocationResult, ToolOutcome, ToolResultEvent, ToolRuntimeError,
};

const RESULT_HOOK_BUDGET: Duration = Duration::from_secs(30);

const MAX_PENDING_DECISIONS: usize = 4096;

struct PendingDecision {
    // Keep the producer's Arc<ToolCall> alive until its address can no longer be looked up.
    input: Arc<ToolInputRewriteInput>,
    decision: PreToolDecision,
}

type PendingDecisions = Arc<Mutex<HashMap<CallKey, PendingDecision>>>;

#[derive(Eq, Hash, PartialEq)]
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
    if let Some(scope) = scope {
        let engine = engine.clone();
        let sessions = sessions.clone();
        let pending = pending.clone();
        ToolInputRewriterPlugin::install_owned(
            ctx.clone(),
            &ToolInputRewriterConfig {
                scope,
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
                            let batch = run_tool_hook(&engine, hook).await;
                            if let Some(patch) = &batch.updated_input {
                                crate::merge::merge_input(&mut arguments, patch, &mut Vec::new());
                            }
                            let key = CallKey::new(input.call(), input.caller(), input.origin());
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
                            // STUB(PreToolUse stop_loop needs Agent Runtime to consume it after
                            // this real tool call settles and before submitting another model request.)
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
                            Some(hook) => before_decision(&run_tool_hook(&engine, hook).await),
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

    register_permission_request(ctx, engine, sessions.clone())?;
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
) -> io::Result<()> {
    let engine = engine.clone();
    ctx.on(Listener::<ToolAskEvent>::around(move |_, request, next| {
        let engine = engine.clone();
        let sessions = sessions.clone();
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
                let batch = run_tool_hook(&engine, hook).await;
                if let PreToolDecision::Deny { reason } = before_decision(&batch) {
                    return Ok(AskResolution::Rejected { reason });
                }
                // STUB(PermissionRequest allow needs an approval-owned, provenance-checked
                // grant path. Ask and defer continue to the existing interaction.)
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
        Ok(ToolOutcome::Completed(output)) if output.is_error => {
            ("PostToolUseFailure", "error", json!(output.content))
        }
        Ok(ToolOutcome::Completed(output)) => (
            "PostToolUse",
            "tool_response",
            json!({"content": output.content, "structured": output.structured, "truncated": output.truncated}),
        ),
        Err(error) => ("PostToolUseFailure", "error", json!(error.to_string())),
        Ok(ToolOutcome::Denied { reason, .. }) => {
            ("PermissionDenied", "reason", json!(reason))
        }
    };
    let arguments = result
        .effective_arguments()
        .unwrap_or(&result.call().arguments);
    let interrupted = matches!(result.outcome(), Err(ToolRuntimeError::Cancelled));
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
    if event == "PermissionDenied" {
        run_tool_hook(engine, request).await;
        return;
    }
    let delivered = tokio::time::timeout(RESULT_HOOK_BUDGET, async {
        let mut batch = run_tool_hook(engine, request.clone()).await;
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
        engine.0.deliver_notification(&request, batch).await
    })
    .await;
    if !matches!(delivered, Ok(Ok(()))) {
        tracing::warn!("hook.notification_delivery_failed");
    }
}

async fn run_tool_hook(
    engine: &HooksHandle,
    mut request: ExecuteCodeAgentHookRequest,
) -> HookBatchResult {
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
        },
        Some(decision @ (HookDecision::Ask | HookDecision::Defer)) => PreToolDecision::Ask {
            reason: reason(decision, "Hook requires tool approval."),
        },
        _ => PreToolDecision::Allow,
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
