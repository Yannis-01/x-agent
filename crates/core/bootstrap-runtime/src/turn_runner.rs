//! 使用注入式 Provider 执行已持久接纳的 Turn。

use crate::mock_runtime::agent_loop::{
    CheckpointSealKey, Kernel, KernelContext, KernelMessage, KernelModelProvider, KernelOutcome,
    KernelRunError, KernelTextGateway, KernelTurnInput, TurnMachine, TurnModelRuntime,
};
use crate::mock_runtime::application::TurnSnapshot;
use crate::{ServerState, approval::is_runtime_approval_id, observability::turn_metrics};
use core_contracts::{ApprovalId, ErrorCategory, PublicModelError, TurnId, TurnState};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::task::spawn_blocking;

mod checkpoint;
pub(crate) use checkpoint::selected_store;
mod claim;
mod models;
mod provider_pin;

use checkpoint::runtime::RuntimeApproval;
use checkpoint::{ResumeRequest, consume_checked, persist_waiting};
use claim::{PreparedTurn, prepare_turn};
pub(crate) use claim::{TurnContextPlugin, TurnContextService, read_context_error};
use models::WaitingTurn;
pub use models::{PendingApproval, TurnRunOutcome, TurnRunnerError};
use provider_pin::ProviderDispatchPin;

/// 一个本地注入式执行入口，供应用调度器执行活动 Turn。
pub struct TurnRunner<'a, P, G> {
    kernel: Kernel<'a, P, G>,
    identity: Arc<()>,
    checkpoint_key: Option<CheckpointSealKey>,
    provider_pin: ProviderDispatchPin,
}

impl<'a, P: KernelModelProvider, G: KernelTextGateway> TurnRunner<'a, P, G> {
    pub fn new(provider: &'a P, gateway: &'a G) -> Self {
        Self::from_kernel(provider, Kernel::new(provider, gateway))
    }

    pub(crate) fn from_kernel(provider: &'a P, kernel: Kernel<'a, P, G>) -> Self {
        Self {
            kernel,
            identity: Arc::new(()),
            checkpoint_key: None,
            provider_pin: ProviderDispatchPin::new(provider),
        }
    }

    /// 使用应用提供的稳定签名密钥支持进程重启后恢复审批。
    pub fn with_checkpoint_key(mut self, key: &CheckpointSealKey) -> Self {
        self.checkpoint_key = Some(key.clone());
        self
    }

    pub(crate) fn with_model_observer(
        mut self,
        observer: &'a dyn crate::mock_runtime::agent_loop::ModelCallObserver,
    ) -> Self {
        self.kernel = self.kernel.with_model_observer(observer);
        self
    }

    pub(crate) fn with_model_runtime(mut self, runtime: &'a dyn TurnModelRuntime) -> Self {
        self.kernel = self.kernel.with_model_runtime(runtime);
        self
    }

    /// 使用可信存储提供的原始输入启动当前活动 Turn。异步模型调用期间不持有应用锁。
    pub async fn run_active(
        &self,
        state: &ServerState,
        turn_id: &TurnId,
        mut context: KernelContext,
    ) -> Result<TurnRunOutcome, TurnRunnerError> {
        let dispatch_start = Instant::now();
        if context.call.turn_id.as_ref() != Some(turn_id)
            || [
                context.call.subject_id.as_str(),
                context.call.request_id.as_str(),
                context.call.trace_id.as_str(),
            ]
            .iter()
            .any(|value| value.trim().is_empty())
        {
            return Err(TurnRunnerError::ContextMismatch);
        }
        let owner = state.clone();
        let selected_turn = turn_id.clone();
        let scope = context.call.clone();
        let max_context_bytes = context.limits.max_context_bytes;
        let PreparedTurn {
            mut machine,
            history,
            input,
            workspace,
            retry_budget,
            runtime,
        } = spawn_blocking(move || prepare_turn(&owner, &selected_turn, &scope, max_context_bytes))
            .await
            .map_err(TurnRunnerError::Background)??;
        context.call.workspace_id = Some(workspace);
        if let Some(runtime) = &runtime {
            // 部署重启可以调整冻结字段，旧 Turn 仍保留更严格的原时限与检索边界。
            context.limits.turn_timeout = context
                .limits
                .turn_timeout
                .min(Duration::from_secs(runtime.turn_deadline_seconds));
            context.limits.provider_timeout = context
                .limits
                .provider_timeout
                .min(Duration::from_secs(runtime.provider_call_deadline_seconds));
            context.limits.tool_timeout = context
                .limits
                .tool_timeout
                .min(Duration::from_secs(runtime.tool_call_deadline_seconds));
            if let Some(deadline) = dispatch_start.checked_add(context.limits.turn_timeout) {
                context.call.deadline = context.call.deadline.min(deadline);
            }
        }
        let retry_budget = match retry_budget {
            Ok(budget) => self
                .provider_pin
                .verify(state, &machine, &context.call)
                .await
                .map(|()| budget),
            Err(error) => Err(error),
        };
        let outcome = match retry_budget {
            Ok(budget) => {
                tracing::Span::current().record("retry_provider", budget.is_some());
                let mut messages = Vec::with_capacity(history.len() * 2 + 1);
                for [user, assistant] in history {
                    messages.push(KernelMessage::User(user));
                    messages.push(KernelMessage::Assistant(assistant));
                }
                messages.push(KernelMessage::User(input));
                let input = KernelTurnInput { messages };
                let _signals = state
                    .transients
                    .bind(&mut context.call, machine.state_version);
                if let Some(budget) = budget {
                    self.kernel
                        .retry_turn(&mut machine, input, &context, budget)
                        .await
                } else {
                    self.kernel.run_turn(&mut machine, input, &context).await
                }
            }
            Err(error) => Err(error),
        };
        self.record_outcome(state, machine, context, outcome).await
    }

    /// 审批提交后消费句柄。内核重新通过能力门禁，已完成的模型步骤不会重复执行。
    pub async fn resume_approval(
        &self,
        state: &ServerState,
        pending: PendingApproval,
    ) -> Result<TurnRunOutcome, TurnRunnerError> {
        let WaitingTurn {
            state: owner,
            runner,
            mut machine,
            mut context,
            checkpoint,
            approval_id,
        } = *pending.0;
        // 审批续跑沿用原 Provider 和门禁，避免执行途中替换版本或策略。
        if !Arc::ptr_eq(&owner.app, &state.app) || !Arc::ptr_eq(&runner, &self.identity) {
            return Err(TurnRunnerError::ContextMismatch);
        }
        if let Some(key) = &self.checkpoint_key {
            let request = ResumeRequest {
                state: owner,
                turn_id: machine.turn_id.clone(),
                approval_id,
                waiting_version: machine.state_version,
                context,
                key: key.clone(),
                original: Some((machine, checkpoint)),
                authorization: None,
            };
            return self.run_checked_approval(state, request).await;
        }
        provider_pin::verify_approval_credential_route(&owner, &machine.turn_id).await?;
        let resumed = transition(&owner, &machine, TurnState::Running, None).await?;
        machine.state = resumed.state;
        machine.state_version = resumed.state_version;
        let signals = state
            .transients
            .bind(&mut context.call, machine.state_version);
        let outcome = self
            .kernel
            .continue_turn(&mut machine, checkpoint, &context)
            .await;
        drop(signals);
        self.record_outcome(&owner, machine, context, outcome).await
    }

    /// 由可信应用使用原已固定的 Provider 和门禁恢复等待中的 Turn。
    /// 审批标识只核对记录，能力是否执行仍由门禁根据已验证的审批决定。
    pub async fn resume_stored_approval(
        &self,
        state: &ServerState,
        turn_id: &TurnId,
        approval_id: &ApprovalId,
        expected_waiting_version: i64,
        context: KernelContext,
    ) -> Result<TurnRunOutcome, TurnRunnerError> {
        let key = self
            .checkpoint_key
            .clone()
            .ok_or(TurnRunnerError::CheckpointKeyRequired)?;
        self.run_checked_approval(
            state,
            ResumeRequest {
                state: state.clone(),
                turn_id: turn_id.clone(),
                approval_id: approval_id.clone(),
                waiting_version: expected_waiting_version,
                context,
                key,
                original: None,
                authorization: None,
            },
        )
        .await
    }

    async fn run_checked_approval(
        &self,
        state: &ServerState,
        request: ResumeRequest,
    ) -> Result<TurnRunOutcome, TurnRunnerError> {
        provider_pin::verify_approval_credential_route(state, &request.turn_id).await?;
        let (mut machine, checkpoint, mut context) =
            spawn_blocking(move || consume_checked(request))
                .await
                .map_err(TurnRunnerError::Background)??;
        let signals = state
            .transients
            .bind(&mut context.call, machine.state_version);
        let outcome = self
            .kernel
            .continue_turn(&mut machine, checkpoint, &context)
            .await;
        drop(signals);
        self.record_outcome(state, machine, context, outcome).await
    }

    async fn record_outcome(
        &self,
        state: &ServerState,
        mut machine: TurnMachine,
        context: KernelContext,
        outcome: Result<KernelOutcome, KernelRunError>,
    ) -> Result<TurnRunOutcome, TurnRunnerError> {
        match outcome {
            Ok(KernelOutcome::Completed { text, usage }) => {
                let owner = state.clone();
                let (turn, text) = spawn_blocking(move || {
                    owner
                        .finish_turn_with_output(&machine.turn_id, machine.state_version, &text)
                        .map(|turn| {
                            turn_metrics::record_model_steps(turn.state, machine.budget.used_steps);
                            (turn, text)
                        })
                })
                .await
                .map_err(TurnRunnerError::Background)?
                .map_err(TurnRunnerError::Persistence)?;
                Ok(TurnRunOutcome::Completed { turn, text, usage })
            }
            Ok(KernelOutcome::WaitingApproval {
                approval_id,
                mut checkpoint,
            }) => {
                let authorization = if is_runtime_approval_id(approval_id.as_str()) {
                    let (capability, provider) = self
                        .kernel
                        .approval_capability(&checkpoint, &context)
                        .ok_or(TurnRunnerError::ContextMismatch)?;
                    let approval =
                        RuntimeApproval::new(&checkpoint, &context, capability, provider)?;
                    approval.seal(&mut checkpoint);
                    Some(approval)
                } else {
                    None
                };
                let (waiting, checkpoint) = if let Some(key) = &self.checkpoint_key {
                    let owner = state.clone();
                    let turn_id = machine.turn_id.clone();
                    let version = machine.state_version;
                    let model_step = machine.budget.used_steps;
                    let key = key.clone();
                    spawn_blocking(move || {
                        persist_waiting(
                            &owner,
                            &turn_id,
                            version,
                            model_step,
                            checkpoint,
                            &key,
                            authorization.as_ref(),
                        )
                    })
                    .await
                    .map_err(TurnRunnerError::Background)??
                } else {
                    if authorization.is_some() {
                        return Err(TurnRunnerError::CheckpointKeyRequired);
                    }
                    let waiting =
                        transition(state, &machine, TurnState::WaitingApproval, None).await?;
                    (waiting, checkpoint)
                };
                machine.state = waiting.state;
                machine.state_version = waiting.state_version;
                Ok(TurnRunOutcome::WaitingApproval(PendingApproval(Box::new(
                    WaitingTurn {
                        state: state.clone(),
                        runner: self.identity.clone(),
                        machine,
                        context,
                        checkpoint,
                        approval_id,
                    },
                ))))
            }
            Err(error) => record_failure(state, &machine, error).await,
        }
    }
}

async fn record_failure(
    state: &ServerState,
    machine: &TurnMachine,
    error: KernelRunError,
) -> Result<TurnRunOutcome, TurnRunnerError> {
    if crate::side_effects::reconcile_unresolved(state, machine).await? {
        return Err(TurnRunnerError::Kernel(KernelRunError::new(
            ErrorCategory::SideEffectUnknown,
            error.usage,
        )));
    }
    // 用户取消已持久完成，由原 Turn 的取消标记通知执行副本。
    if !(error.category == ErrorCategory::Cancelled && machine.is_cancelled()) {
        transition(state, machine, TurnState::Failed, error.model_error()).await?;
    }
    Err(TurnRunnerError::Kernel(error))
}

async fn transition(
    state: &ServerState,
    machine: &TurnMachine,
    next: TurnState,
    model_error: Option<PublicModelError>,
) -> Result<TurnSnapshot, TurnRunnerError> {
    let owner = state.clone();
    let turn_id = machine.turn_id.clone();
    let version = machine.state_version;
    let used_steps = machine.budget.used_steps;
    spawn_blocking(move || {
        let persisted =
            owner.persist_turn_state_with_model_error(&turn_id, version, next, model_error)?;
        turn_metrics::record_model_steps(persisted.state, used_steps);
        Ok(persisted)
    })
    .await
    .map_err(TurnRunnerError::Background)?
    .map_err(TurnRunnerError::Persistence)
}
