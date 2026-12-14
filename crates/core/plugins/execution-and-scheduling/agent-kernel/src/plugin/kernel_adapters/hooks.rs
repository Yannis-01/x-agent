//! Translate generic execution observations into the product's legacy extension protocol.
use crate::r#loop::{
    LoopHookDecision, LoopHooks, LoopHostContext, LoopHostContexts, NoopLoopHooks,
};
use agent_core_kernel::r#loop::hooks as kernel;
use agent_runtime_contracts::execution_and_scheduling as legacy;
use agent_runtime_contracts::services::execution_and_scheduling as events;
use core_contracts::TurnId;
use core_contracts::agent_kernel::{DurableFact, KernelError, KernelErrorCode, RunId, ToolOutcome};
use futures_util::future::BoxFuture;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub(crate) struct HostHooks {
    hooks: Arc<dyn LoopHooks>,
    context: Option<LoopHostContext>,
    contexts: Option<Arc<dyn LoopHostContexts>>,
    payloads: Mutex<HashMap<RunId, legacy::LoopPayload>>,
}

impl HostHooks {
    pub(crate) fn new(
        hooks: Option<Arc<dyn LoopHooks>>,
        context: Option<LoopHostContext>,
        contexts: Option<Arc<dyn LoopHostContexts>>,
    ) -> Self {
        Self {
            hooks: hooks.unwrap_or_else(|| Arc::new(NoopLoopHooks)),
            context,
            contexts,
            payloads: Mutex::new(HashMap::new()),
        }
    }

    fn context(&self, turn: &TurnId, run: &RunId) -> Option<LoopHostContext> {
        self.context
            .clone()
            .or_else(|| self.contexts.as_ref()?.context_for(turn, run))
    }

    fn payload(
        &self,
        snapshot: &kernel::HookSnapshot,
        context: &LoopHostContext,
    ) -> Result<legacy::LoopPayload, KernelError> {
        let mut payload = self
            .payloads
            .lock()
            .map_err(|_| lock_error())?
            .get(&snapshot.run_id)
            .cloned()
            .unwrap_or_default();
        payload.agent_context = context.agent_context.clone();
        payload.turn = Default::default();
        if let Some(DurableFact::ModelResponseCommitted {
            content,
            tool_calls,
            ..
        }) = snapshot
            .facts
            .iter()
            .rev()
            .map(|fact| &fact.fact)
            .find(|fact| matches!(fact, DurableFact::ModelResponseCommitted { .. }))
        {
            payload.turn.model_response = content
                .iter()
                .filter_map(|block| match block {
                    core_contracts::agent_kernel::ModelBlock::Text(text) => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("");
            payload.turn.tool_calls = tool_calls
                .iter()
                .map(|call| call.tool_name.clone())
                .collect();
        }
        payload.turn.tool_results = outcomes(snapshot).iter().map(legacy_result).collect();
        Ok(payload)
    }

    fn adopt(
        &self,
        run: &RunId,
        decision: LoopHookDecision,
    ) -> Result<kernel::HookDecision, KernelError> {
        let mut payload = decision.payload;
        let input = payload.prompt.take().map(|prompt| prompt.text);
        let stop = decision
            .stop
            .or_else(|| payload.stop_signal.take().map(|signal| signal.stop_reason))
            .map(|reason| serde_json::to_string(&reason).map(kernel::StopReason::Extension))
            .transpose()
            .map_err(|_| {
                KernelError::new(
                    KernelErrorCode::InvalidInput,
                    "extension stop encoding failed",
                )
            })?;
        self.payloads
            .lock()
            .map_err(|_| lock_error())?
            .insert(run.clone(), payload);
        Ok(kernel::HookDecision { input, stop })
    }
}

impl kernel::LoopHooks for HostHooks {
    fn lifecycle<'a>(
        &'a self,
        stage: kernel::LoopLifecycleStage,
        snapshot: kernel::HookSnapshot,
    ) -> BoxFuture<'a, Result<kernel::HookDecision, KernelError>> {
        Box::pin(async move {
            let Some(context) = self.context(&snapshot.turn_id, &snapshot.run_id) else {
                return Ok(kernel::HookDecision::default());
            };
            let stage = match stage {
                kernel::LoopLifecycleStage::BeforeLoopStart => {
                    events::LoopLifecycleStage::BeforeLoopStart
                }
                kernel::LoopLifecycleStage::BeforeTurnStart => {
                    events::LoopLifecycleStage::BeforeTurnStart
                }
                kernel::LoopLifecycleStage::AfterTurnEnd => {
                    events::LoopLifecycleStage::AfterTurnEnd
                }
                kernel::LoopLifecycleStage::BeforeLoopEnd => {
                    events::LoopLifecycleStage::BeforeLoopEnd
                }
            };
            let summary = summary(&snapshot);
            let decision = self
                .hooks
                .lifecycle(events::LoopLifecycleHook {
                    session_id: context.session_id.clone(),
                    run_id: legacy::RunId::new(snapshot.run_id.as_str()),
                    turn_id: matches!(
                        stage,
                        events::LoopLifecycleStage::BeforeTurnStart
                            | events::LoopLifecycleStage::AfterTurnEnd
                    )
                    .then(|| snapshot.turn_id.clone()),
                    stage,
                    payload: self.payload(&snapshot, &context)?,
                    run_usage: summary.usage.clone(),
                    turn_usage: (stage == events::LoopLifecycleStage::AfterTurnEnd)
                        .then_some(summary.usage),
                })
                .await
                .map_err(extension_error)?;
            self.adopt(&snapshot.run_id, decision)
        })
    }

    fn phase<'a>(
        &'a self,
        stage: kernel::Phase,
        result: Option<kernel::PhaseResult>,
        snapshot: kernel::HookSnapshot,
    ) -> BoxFuture<'a, Result<kernel::HookDecision, KernelError>> {
        Box::pin(async move {
            let Some(context) = self.context(&snapshot.turn_id, &snapshot.run_id) else {
                return Ok(kernel::HookDecision::default());
            };
            let decision = self
                .hooks
                .phase(events::LoopPhaseHook {
                    session_id: context.session_id.clone(),
                    run_id: legacy::RunId::new(snapshot.run_id.as_str()),
                    turn_id: snapshot.turn_id.clone(),
                    phase: phase(stage),
                    result: result.map(phase_result),
                    payload: self.payload(&snapshot, &context)?,
                })
                .await
                .map_err(extension_error)?;
            self.adopt(&snapshot.run_id, decision)
        })
    }

    fn continuation<'a>(
        &'a self,
        snapshot: kernel::HookSnapshot,
    ) -> BoxFuture<'a, Result<Option<String>, KernelError>> {
        Box::pin(async move {
            let Some(context) = self.context(&snapshot.turn_id, &snapshot.run_id) else {
                return Ok(None);
            };
            let decision = self
                .hooks
                .continuation(events::LoopContinuationInput {
                    session_id: context.session_id,
                    run_id: legacy::RunId::new(snapshot.run_id.as_str()),
                    turn: summary(&snapshot),
                    turn_count: snapshot.reply_count as usize,
                    tool_call_count: snapshot.tool_call_count,
                    error: None,
                })
                .await
                .map_err(extension_error)?;
            Ok(decision
                .is_continue
                .then(|| decision.input.unwrap_or_else(|| "continue".into())))
        })
    }

    fn stage<'a>(
        &'a self,
        stage: kernel::LoopStage,
        turn_id: TurnId,
        run_id: RunId,
        turn_scoped: bool,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let ending = matches!(stage, kernel::LoopStage::LoopEnd { .. });
            if let Some(context) = self.context(&turn_id, &run_id) {
                self.hooks
                    .stage(
                        stage_notification(stage),
                        context,
                        turn_scoped.then_some(turn_id),
                    )
                    .await;
            }
            if ending {
                if let Ok(mut payloads) = self.payloads.lock() {
                    payloads.remove(&run_id);
                }
            }
        })
    }
}

fn lock_error() -> KernelError {
    KernelError::new(
        KernelErrorCode::Internal,
        "extension state lock is poisoned",
    )
}
fn extension_error(_: String) -> KernelError {
    KernelError::new(KernelErrorCode::Internal, "host extension failed")
}

fn phase(value: kernel::Phase) -> legacy::Phase {
    match value {
        kernel::Phase::ContextAssembly => legacy::Phase::ContextAssembly,
        kernel::Phase::ModelRequest => legacy::Phase::ModelRequest,
        kernel::Phase::ToolExecution => legacy::Phase::ToolExecution,
    }
}
fn phase_result(value: kernel::PhaseResult) -> legacy::PhaseResult {
    match value {
        kernel::PhaseResult::Completed => legacy::PhaseResult::Completed,
        kernel::PhaseResult::Failed => legacy::PhaseResult::Failed,
        kernel::PhaseResult::NotExecuted => legacy::PhaseResult::NotExecuted,
    }
}

fn stop(value: kernel::StopReason) -> legacy::StopReason {
    match value {
        kernel::StopReason::MaxTurns => legacy::StopReason::MaxTurns,
        kernel::StopReason::Extension(encoded) => serde_json::from_str(&encoded)
            .unwrap_or_else(|_| legacy::StopReason::Requested("host-extension".into())),
    }
}

fn stage_notification(value: kernel::LoopStage) -> events::LoopStage {
    match value {
        kernel::LoopStage::LoopStart => events::LoopStage::LoopStart,
        kernel::LoopStage::TurnStart => events::LoopStage::TurnStart,
        kernel::LoopStage::Before(value) => events::LoopStage::Before(phase(value)),
        kernel::LoopStage::After {
            phase: value,
            result,
            tool_call_count,
            ..
        } => events::LoopStage::After {
            phase: phase(value),
            result: phase_result(result),
            skipped: None,
            error: None,
            tool_call_count,
        },
        kernel::LoopStage::TurnEnd => events::LoopStage::TurnEnd,
        kernel::LoopStage::Finalized {
            finalize_complete,
            succeeded,
            stop_reason,
        } => events::LoopStage::Finalized {
            finalize_complete,
            succeeded,
            stop_reason: stop_reason.map(stop),
        },
        kernel::LoopStage::LoopEnd {
            outcome,
            stop_reason,
            turn_count,
        } => events::LoopStage::LoopEnd {
            outcome: match outcome {
                kernel::LoopOutcome::Completed => legacy::LoopOutcome::Completed,
                kernel::LoopOutcome::Interrupted => legacy::LoopOutcome::Interrupted,
                kernel::LoopOutcome::Stopped => legacy::LoopOutcome::Stopped,
                kernel::LoopOutcome::Failed => legacy::LoopOutcome::Failed,
            },
            stop_reason: stop_reason.map(stop),
            turn_count,
        },
    }
}

fn outcomes(snapshot: &kernel::HookSnapshot) -> Vec<ToolOutcome> {
    snapshot
        .facts
        .iter()
        .filter_map(|envelope| match &envelope.fact {
            DurableFact::ToolOutcomeCommitted { outcome, .. } => Some(outcome.clone()),
            _ => None,
        })
        .collect()
}

fn summary(snapshot: &kernel::HookSnapshot) -> legacy::TurnSummary {
    let mut usage = legacy::UsageSummary::default();
    for envelope in &snapshot.facts {
        if let DurableFact::ModelResponseCommitted { usage: reply, .. } = &envelope.fact {
            usage.model_requests = usage.model_requests.saturating_add(1);
            usage.prompt_tokens = usage.prompt_tokens.saturating_add(reply.input_tokens);
            usage.completion_tokens = usage.completion_tokens.saturating_add(reply.output_tokens);
        }
    }
    usage.tool_calls = outcomes(snapshot).len() as u32;
    let terminal = snapshot
        .facts
        .iter()
        .rev()
        .find_map(|envelope| match envelope.fact {
            DurableFact::RunTerminal { terminal } => Some(terminal),
            _ => None,
        });
    legacy::TurnSummary {
        turn_id: snapshot.turn_id.clone(),
        succeeded: true,
        model_submitted: usage.model_requests > 0,
        tools_submitted: usage.tool_calls,
        finalize_complete: terminal.is_some(),
        usage,
        phases: snapshot
            .phases
            .iter()
            .map(|record| legacy::PhaseRecord {
                phase: phase(record.phase),
                result: phase_result(record.result),
                skipped: None,
            })
            .collect(),
        stop_reason: snapshot.stop_reason.clone().map(stop),
        ..Default::default()
    }
}

fn legacy_result(value: &ToolOutcome) -> legacy::ToolResult {
    match value {
        ToolOutcome::Succeeded(data) => legacy::ToolResult::Completed(legacy::ToolResultData {
            content: data
                .content
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| data.content.to_string()),
            structured: Some(data.content.clone()),
            truncated: false,
            is_error: false,
        }),
        ToolOutcome::Failed(data) => legacy::ToolResult::Failed {
            kind: legacy::ToolFailureKind::Execution,
            detail: data.message.clone(),
        },
        ToolOutcome::Denied(data) => legacy::ToolResult::Rejected {
            reason: data.message.clone(),
            code: Some(format!("{:?}", data.reason)),
        },
        ToolOutcome::Cancelled(_) => legacy::ToolResult::Cancelled,
        ToolOutcome::OutcomeUnknown(_) => legacy::ToolResult::OutcomeUnknown,
    }
}
