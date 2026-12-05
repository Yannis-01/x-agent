//! 模型调用、文本能力反馈和应用层审批续跑。

use crate::v1::agent_loop::{
    EmptyToolGateway, KernelLimits, KernelMessage, KernelModelProvider, KernelModelRequest,
    KernelTextGateway, KernelUsage, ModelAction, ModelCallObserver, ModelFailure, ModelReply,
    TextOperation, TextToolCall, TextToolFeedback, TextToolOutcome, TurnMachine, TurnModelRuntime,
    execution_limits::{check_active, guarded_call, guarded_call_until_complete},
};
use core_contracts::{
    ApprovalId, CallContext, ErrorCategory, ModelFailureDetail, PublicModelError,
    ToolProgressPhase, TurnState,
};
use futures_util::StreamExt;
use model_access_contracts::inference::{CallControls, CallFailure, Chunk, PrepareCallOptions};
use std::fmt;

mod model_inference;
mod retry_budget;
mod state;

use model_inference::{kernel_prepare_failure, kernel_reply, turn_input};
pub use retry_budget::{TextBudgetSnapshot, TextRetryBudget};

use state::{CheckpointData, CheckpointTime, Execution, Owner, Progress};
pub use state::{CheckpointError, CheckpointSealKey, TurnCheckpoint, WaitingCheckpointBinding};

pub struct KernelTurnInput {
    /// 应用层组装的调用历史，包括当前用户输入。
    pub messages: Vec<KernelMessage>,
}

pub struct KernelContext {
    pub call: CallContext,
    pub limits: KernelLimits,
}

#[derive(Debug)]
pub enum KernelOutcome {
    Completed {
        text: String,
        usage: KernelUsage,
    },
    WaitingApproval {
        approval_id: ApprovalId,
        checkpoint: TurnCheckpoint,
    },
}

#[derive(Debug, Eq, PartialEq)]
pub struct KernelRunError {
    pub category: ErrorCategory,
    pub usage: KernelUsage,
    model_error: Option<PublicModelError>,
}

impl KernelRunError {
    pub fn new(category: ErrorCategory, usage: KernelUsage) -> Self {
        Self {
            category,
            usage,
            model_error: None,
        }
    }

    pub fn model_error(&self) -> Option<PublicModelError> {
        self.model_error
    }
}

impl fmt::Display for KernelRunError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.category.code())
    }
}

impl std::error::Error for KernelRunError {}

/// 以独占 Turn 为单位顺序执行模型与纯文本能力。应用层负责状态迁移、持久化和对账。
pub struct Kernel<'a, P, G> {
    provider: &'a P,
    gateway: &'a G,
    model_runtime: Option<&'a dyn TurnModelRuntime>,
    model_observer: Option<&'a dyn ModelCallObserver>,
}

impl<'a, P: KernelModelProvider> Kernel<'a, P, EmptyToolGateway> {
    /// 独立运行只需要可用的模型端口。未经装配的工具操作按拒绝处理。
    pub fn text_only(provider: &'a P) -> Self {
        Self::new(provider, &EmptyToolGateway)
    }
}

impl<'a, P: KernelModelProvider, G: KernelTextGateway> Kernel<'a, P, G> {
    pub fn new(provider: &'a P, gateway: &'a G) -> Self {
        Self {
            provider,
            gateway,
            model_runtime: None,
            model_observer: None,
        }
    }

    /// 装配宿主提供的模型运行时，供本轮的各次模型调用使用。
    pub fn with_model_runtime(mut self, runtime: &'a dyn TurnModelRuntime) -> Self {
        self.model_runtime = Some(runtime);
        self
    }

    pub fn with_model_observer(mut self, observer: &'a dyn ModelCallObserver) -> Self {
        self.model_observer = Some(observer);
        self
    }

    pub fn approval_capability(
        &self,
        checkpoint: &TurnCheckpoint,
        context: &KernelContext,
    ) -> Option<(
        crate::v1::agent_loop::ApprovalCapability,
        crate::v1::agent_loop::TextProviderIdentity,
    )> {
        let provider = self.provider.approval_provider_identity()?;
        let capability = self
            .gateway
            .approval_capability(checkpoint.pending_tool_call(), &context.call)?;
        Some((capability, provider))
    }

    pub async fn run_turn(
        &self,
        turn: &mut TurnMachine,
        input: KernelTurnInput,
        context: &KernelContext,
    ) -> Result<KernelOutcome, KernelRunError> {
        self.run_input(turn, input, context, None).await
    }

    /// 仅受信任的文本 Provider 使用已持久化预算从原输入重试，不产生工具调用或待审批状态。
    pub async fn retry_turn(
        &self,
        turn: &mut TurnMachine,
        input: KernelTurnInput,
        context: &KernelContext,
        budget: impl Into<TextRetryBudget>,
    ) -> Result<KernelOutcome, KernelRunError> {
        if self.model_observer.is_none() || self.provider.text_provider_identity().is_none() {
            return Err(KernelRunError::new(
                ErrorCategory::PermissionDenied,
                KernelUsage::default(),
            ));
        }
        self.run_input(turn, input, context, Some(budget.into()))
            .await
    }

    async fn run_input(
        &self,
        turn: &mut TurnMachine,
        input: KernelTurnInput,
        context: &KernelContext,
        retry_budget: Option<TextRetryBudget>,
    ) -> Result<KernelOutcome, KernelRunError> {
        let cancellation = turn.cancellation_token();
        let mut limits = context.limits;
        let mut deadline = limits.turn_deadline(context.call.deadline);
        let mut timing = CheckpointTime::capture(deadline);
        let mut usage = KernelUsage::default();
        let allow_tools = retry_budget.is_none();
        let empty_error = |category| KernelRunError::new(category, KernelUsage::default());
        validate_context(turn, &context.call).map_err(empty_error)?;
        if turn.budget.used_steps != 0 || turn.budget.used_tool_calls != 0 {
            return Err(empty_error(ErrorCategory::Conflict));
        }
        if let Some(retry) = retry_budget {
            let budget = match retry {
                TextRetryBudget::Legacy(budget) => budget,
                TextRetryBudget::Recorded(snapshot) => {
                    let (saved_usage, saved_time) = snapshot
                        .restore(&mut limits, &mut deadline)
                        .map_err(empty_error)?;
                    usage = saved_usage;
                    timing = Some(saved_time);
                    snapshot.budget
                }
            };
            if budget.used_steps > budget.max_steps
                || budget.used_tool_calls > budget.max_tool_calls
                || budget.max_steps > turn.budget.max_steps
                || budget.max_tool_calls > turn.budget.max_tool_calls
            {
                return Err(empty_error(ErrorCategory::Conflict));
            }
            turn.budget = budget;
        }
        check_active(&cancellation, &context.call, deadline).map_err(empty_error)?;
        let mut progress =
            Progress::from_input(input, limits.max_context_bytes).map_err(empty_error)?;
        progress.usage = usage;
        let context = KernelContext {
            call: context.call.clone(),
            limits,
        };
        self.drive(
            Execution {
                turn,
                context: &context,
                cancellation,
                deadline,
                timing,
                progress,
            },
            None,
            allow_tools,
        )
        .await
    }

    /// 使用原限额继续已确认的 Turn。审批标识只是门禁查找线索，由应用层重新核验。
    pub async fn continue_turn(
        &self,
        turn: &mut TurnMachine,
        checkpoint: TurnCheckpoint,
        context: &KernelContext,
    ) -> Result<KernelOutcome, KernelRunError> {
        if checkpoint.0.restored {
            checkpoint
                .validate_resuming(turn, context)
                .map_err(|category| KernelRunError::new(category, checkpoint.usage()))?;
        }
        let CheckpointData {
            owner,
            budget,
            limits,
            deadline,
            timing,
            restored,
            progress,
            call,
            approval_id,
            ..
        } = *checkpoint.0;
        let error = |category| KernelRunError::new(category, progress.usage);
        validate_context(turn, &context.call).map_err(error)?;
        if owner != Owner::new(turn, &context.call)
            || (!restored && budget != turn.budget)
            || limits != context.limits
        {
            return Err(error(ErrorCategory::Conflict));
        }
        let cancellation = turn.cancellation_token();
        let deadline = deadline.min(context.call.deadline);
        check_active(&cancellation, &context.call, deadline).map_err(error)?;
        if restored {
            turn.budget = budget;
        }
        self.drive(
            Execution {
                turn,
                context,
                cancellation,
                deadline,
                timing: timing.and_then(|saved| saved.restrict(deadline)),
                progress,
            },
            Some((call, Some(approval_id))),
            true,
        )
        .await
    }

    async fn drive(
        &self,
        mut execution: Execution<'_>,
        mut pending: Option<(TextToolCall, Option<ApprovalId>)>,
        allow_tools: bool,
    ) -> Result<KernelOutcome, KernelRunError> {
        loop {
            // 续跑从检查点指定的待执行调用继续，已经进入消息历史的工具结果直接供模型使用。
            if let Some((call, approval_id)) = pending.take() {
                execution.check_model_capacity()?;
                let feedback = match self
                    .dispatch_tool_call(&execution, &call, approval_id.as_ref())
                    .await?
                {
                    TextToolOutcome::Completed(text) => TextToolFeedback::Completed(text),
                    TextToolOutcome::Denied => TextToolFeedback::Denied,
                    TextToolOutcome::ApprovalRequired(id) => {
                        if id.as_str().trim().is_empty() {
                            return Err(execution.error(ErrorCategory::Validation));
                        }
                        return Ok(execution.pause(call, id));
                    }
                };
                execution.push_message(KernelMessage::ToolResult {
                    call_id: call.call_id,
                    feedback,
                })?;
            }

            match self.model_step(&mut execution).await? {
                ModelAction::Final(text) => {
                    // 最终回复也受文本大小约束，避免返还未限制的 Provider 输出。
                    if text.len() > execution.context.limits.max_context_bytes {
                        return Err(execution.error(ErrorCategory::ResourceExhausted));
                    }
                    return Ok(KernelOutcome::Completed {
                        text,
                        usage: execution.progress.usage,
                    });
                }
                ModelAction::TextTool(call) => {
                    if !allow_tools {
                        return Err(execution.error(ErrorCategory::PermissionDenied));
                    }
                    execution.check_model_capacity()?;
                    execution.push_message(KernelMessage::ToolCall(call.clone()))?;
                    execution
                        .turn
                        .consume_tool_call()
                        .map_err(|error| execution.error(error.category()))?;
                    pending = Some((call, None));
                }
            }
        }
    }

    /// 使用 `execution` 中的消息、剩余预算和截止时间发起下一次模型调用。
    /// 目录模式下逐块转发文本增量，并按终态回执结算可信用量。返回下一步内核动作或错误。
    async fn model_step(
        &self,
        execution: &mut Execution<'_>,
    ) -> Result<ModelAction, KernelRunError> {
        execution.check_model_capacity()?;
        let limits = execution.context.limits;
        let mut call = execution.context.call.clone();
        call.deadline = limits.provider_deadline(execution.deadline);
        check_active(&execution.cancellation, &call, call.deadline)
            .map_err(|category| execution.error(category))?;
        let usage = execution.progress.usage;
        let request = KernelModelRequest {
            messages: &execution.progress.messages,
            remaining_tokens: usage.remaining_tokens(limits),
            remaining_cost_micros: usage.remaining_cost(limits),
        };
        let version = execution.turn.state_version;
        // 先验证 Provider 和请求边界，再扣减预算。实际调用前记录扣减后的持久预算位置。
        self.provider
            .preflight(&request, &call)
            .map_err(|category| execution.error(category))?;
        check_active(&execution.cancellation, &call, call.deadline)
            .map_err(|category| execution.error(category))?;
        execution
            .turn
            .consume_step()
            .map_err(|error| execution.error(error.category()))?;
        let budget = execution.turn.budget;
        let observation = if let Some(observer) = self.model_observer {
            let pending = TextBudgetSnapshot::pending(budget, usage, execution.timing, limits)
                .map_err(|category| execution.error(category))?;
            observer
                .started(&call, version, pending, &request)
                .await
                .map_err(|category| execution.error(category))?;
            Some((observer, pending))
        } else {
            None
        };
        let result = guarded_call(&execution.cancellation, &call, |child_context| async move {
            let Some(model_runtime) = self.model_runtime else {
                return Ok(self.provider.complete(request, child_context).await);
            };
            let runtime = model_runtime.bind(&request, child_context.clone());
            let input = turn_input(&request, &child_context);
            let mut controls = CallControls::default();
            controls.max_output_tokens_override = u32::try_from(request.remaining_tokens).ok();
            let options = PrepareCallOptions {
                target: None,
                controls: Some(controls),
            };
            let prepared = match runtime
                .prepare_call(Some(options), Some(input.signal.clone()))
                .await
            {
                Ok(prepared) => prepared,
                Err(error) => return Ok(Err(kernel_prepare_failure(error))),
            };
            let mut stream = prepared.stream(input);
            while let Some(chunk) = stream.next().await {
                match chunk {
                    Chunk::TextDelta { text, .. } => child_context.emit_token(&text),
                    Chunk::Finish(terminal) => {
                        return Ok(terminal
                            .map_err(CallFailure::into_kernel_failure)
                            .and_then(kernel_reply));
                    }
                    _ => {}
                }
                // 连续就绪的流也要让取消与截止时间继续被轮询。
                tokio::task::consume_budget().await;
            }
            Ok(Err(ModelFailure::from_detail(
                ModelFailureDetail::Truncated,
            )))
        })
        .await;
        let model_error = result
            .as_ref()
            .ok()
            .and_then(|outcome| outcome.as_ref().err())
            .map(ModelFailure::to_public_error);
        let result = result
            .map_err(ModelFailure::from)
            .and_then(|outcome| outcome);
        let receipt = match &result {
            Ok(reply) => Some(reply.usage),
            Err(failure) => failure.usage,
        };
        // 收到回执时先计入实际消耗，包括最后一步超出预算的情况。
        let accounting = receipt.map_or(Ok(()), |usage| {
            execution.progress.usage.record(usage, limits)
        });
        if let Some((observer, pending)) = observation {
            observer
                .finished(
                    &call,
                    version,
                    budget.used_steps,
                    result
                        .as_ref()
                        .map(|_| ())
                        .map_err(|failure| failure.category),
                    receipt.map(|_| pending.settled(execution.progress.usage)),
                )
                .await
                .map_err(|category| execution.error(category))?;
        }
        let ModelReply { action, .. } = result.map_err(|failure| KernelRunError {
            model_error,
            ..execution.error(failure.category)
        })?;
        accounting.map_err(|category| execution.error(category))?;
        check_active(&execution.cancellation, &call, call.deadline)
            .map_err(|category| execution.error(category))?;
        Ok(action)
    }

    async fn dispatch_tool_call(
        &self,
        execution: &Execution<'_>,
        request: &TextToolCall,
        approval_id: Option<&ApprovalId>,
    ) -> Result<TextToolOutcome, KernelRunError> {
        let mut call = execution.context.call.clone();
        call.deadline = execution.context.limits.tool_deadline(execution.deadline);
        let operation = match request.operation {
            TextOperation::Uppercase => "uppercase",
            TextOperation::CountCharacters => "count_characters",
            TextOperation::SaveArtifact => "save_artifact",
        };
        let invoke = |child_context: CallContext| {
            child_context.emit_tool_progress(operation, ToolProgressPhase::Started);
            self.gateway.invoke_for_turn(
                request,
                approval_id,
                child_context,
                execution.turn.state_version,
                execution.turn.budget,
            )
        };
        let result = if request.operation == TextOperation::SaveArtifact {
            guarded_call_until_complete(&execution.cancellation, &call, invoke).await
        } else {
            guarded_call(&execution.cancellation, &call, invoke).await
        };
        let phase = match &result {
            Ok(TextToolOutcome::Completed(_)) => Some(ToolProgressPhase::Completed),
            Ok(TextToolOutcome::Denied) => Some(ToolProgressPhase::Denied),
            Ok(TextToolOutcome::ApprovalRequired(_)) => Some(ToolProgressPhase::ApprovalRequired),
            Err(ErrorCategory::Cancelled | ErrorCategory::Timeout) => None,
            Err(_) => Some(ToolProgressPhase::Failed),
        };
        if let Some(phase) = phase {
            call.emit_tool_progress(operation, phase);
        }
        let result = result.map_err(|category| execution.error(category))?;
        check_active(&execution.cancellation, &call, call.deadline)
            .map_err(|category| execution.error(category))?;
        Ok(result)
    }
}

fn validate_context(turn: &TurnMachine, call: &CallContext) -> Result<(), ErrorCategory> {
    if turn.state != TurnState::Running || call.turn_id.as_ref() != Some(&turn.turn_id) {
        return Err(ErrorCategory::Conflict);
    }
    let Some(session_id) = call.session_id.as_ref() else {
        return Err(ErrorCategory::Validation);
    };
    if [
        call.subject_id.as_str(),
        session_id.as_str(),
        call.request_id.as_str(),
        call.trace_id.as_str(),
    ]
    .iter()
    .any(|identity| identity.trim().is_empty())
    {
        return Err(ErrorCategory::Validation);
    }
    Ok(())
}
