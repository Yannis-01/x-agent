//! 使用可控的本机 Provider 与纯文本能力验证内核循环。

use super::*;
use core_contracts::{ApprovalId, CallContext, ToolProgressPhase, TransientUpdate};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[path = "execution/checkpoint.rs"]
mod checkpoint;
#[path = "execution/preflight.rs"]
mod preflight;
#[path = "execution/streaming.rs"]
mod streaming;

struct ScriptedProvider {
    replies: Mutex<VecDeque<ModelReply>>,
    requests: Mutex<Vec<Vec<KernelMessage>>>,
    allowances: Mutex<Vec<(u64, u64)>>,
}

impl ScriptedProvider {
    fn new(replies: impl IntoIterator<Item = ModelReply>) -> Self {
        Self {
            replies: Mutex::new(replies.into_iter().collect()),
            requests: Mutex::default(),
            allowances: Mutex::default(),
        }
    }
}

impl KernelModelProvider for ScriptedProvider {
    async fn complete(
        &self,
        request: KernelModelRequest<'_>,
        _: CallContext,
    ) -> Result<ModelReply, ModelFailure> {
        self.requests
            .lock()
            .unwrap()
            .push(request.messages.to_vec());
        self.allowances
            .lock()
            .unwrap()
            .push((request.remaining_tokens, request.remaining_cost_micros));
        Ok(self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("expected model call"))
    }
}

#[derive(Default)]
struct TextGateway {
    authorizations: Mutex<Vec<Option<ApprovalId>>>,
    require_approval: bool,
}

impl KernelTextGateway for TextGateway {
    async fn invoke(
        &self,
        call: &TextToolCall,
        approval: Option<&ApprovalId>,
        _: CallContext,
    ) -> Result<TextToolOutcome, ErrorCategory> {
        self.authorizations.lock().unwrap().push(approval.cloned());
        if self.require_approval && approval.is_none() {
            return Ok(TextToolOutcome::ApprovalRequired("approval-1".into()));
        }
        Ok(TextToolOutcome::Completed(call.text.to_uppercase()))
    }
}

fn running(steps: u32, tools: u32) -> TurnMachine {
    let mut turn = TurnMachine::new("turn-1".into(), Budget::new(steps, tools));
    turn.transition_path(&[TurnState::Admitted, TurnState::Running])
        .unwrap();
    turn
}

fn context() -> KernelContext {
    let mut call = CallContext::new(
        "request-1".into(),
        "trace-1".into(),
        Instant::now() + Duration::from_secs(10),
        "owner".into(),
    );
    call.session_id = Some("session-1".into());
    call.turn_id = Some("turn-1".into());
    KernelContext {
        call,
        limits: KernelLimits::new(1024, 100, 100),
    }
}

fn input() -> KernelTurnInput {
    KernelTurnInput {
        messages: vec![KernelMessage::User("summarize".into())],
    }
}

fn reply(action: ModelAction, tokens: u64) -> ModelReply {
    ModelReply {
        action,
        usage: ModelUsage {
            output_tokens: tokens,
            ..ModelUsage::default()
        },
    }
}

fn tool(id: &str) -> ModelAction {
    ModelAction::TextTool(TextToolCall {
        call_id: id.into(),
        operation: TextOperation::Uppercase,
        text: "abc".into(),
    })
}

#[tokio::test]
async fn text_only_core_denies_unconfigured_tools_and_continues() {
    let provider = ScriptedProvider::new([
        reply(
            ModelAction::TextTool(TextToolCall {
                call_id: "save-1".into(),
                operation: TextOperation::SaveArtifact,
                text: "不会写入".into(),
            }),
            1,
        ),
        reply(ModelAction::Final("完成".into()), 1),
    ]);
    let kernel = Kernel::text_only(&provider);
    let mut turn = running(2, 1);
    let outcome = kernel
        .run_turn(&mut turn, input(), &context())
        .await
        .unwrap();

    assert!(matches!(outcome, KernelOutcome::Completed { text, .. } if text == "完成"));
    assert!(matches!(
        provider.requests.lock().unwrap()[1].last(),
        Some(KernelMessage::ToolResult { call_id, feedback: TextToolFeedback::Denied })
            if call_id == "save-1"
    ));
}

#[tokio::test]
async fn cached_tokens_are_not_counted_twice_and_cost_is_carried_forward() {
    let provider = ScriptedProvider::new([
        ModelReply {
            action: tool("call-1"),
            usage: ModelUsage {
                input_tokens: 60,
                output_tokens: 10,
                cached_input_tokens: 40,
                cost_micros: 75,
            },
        },
        reply(ModelAction::Final("done".into()), 30),
    ]);
    let gateway = TextGateway::default();
    let kernel = Kernel::new(&provider, &gateway);
    let mut turn = running(2, 1);
    let outcome = kernel
        .run_turn(&mut turn, input(), &context())
        .await
        .unwrap();
    assert!(matches!(outcome, KernelOutcome::Completed { usage, .. }
            if usage.cached_input_tokens == 40 && usage.output_tokens == 40 && usage.cost_micros == 75));
    assert_eq!(*provider.allowances.lock().unwrap(), [(100, 100), (30, 25)]);
}

#[tokio::test]
async fn incomplete_call_context_is_rejected_before_provider() {
    let provider = ScriptedProvider::new([reply(ModelAction::Final("done".into()), 1)]);
    let gateway = TextGateway::default();
    let kernel = Kernel::new(&provider, &gateway);
    let mut turn = running(1, 1);
    let mut ctx = context();
    ctx.call.trace_id = "".into();
    let error = kernel.run_turn(&mut turn, input(), &ctx).await.unwrap_err();
    assert_eq!(error.category, ErrorCategory::Validation);
    assert!(provider.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_fresh_run_cannot_reset_an_existing_turns_token_budget() {
    let provider = ScriptedProvider::new([
        reply(ModelAction::Final("first".into()), 100),
        reply(ModelAction::Final("second".into()), 100),
    ]);
    let gateway = TextGateway::default();
    let kernel = Kernel::new(&provider, &gateway);
    let mut turn = running(2, 1);
    let ctx = context();
    kernel.run_turn(&mut turn, input(), &ctx).await.unwrap();
    let second = kernel.run_turn(&mut turn, input(), &ctx).await.unwrap_err();
    assert_eq!(second.category, ErrorCategory::Conflict);
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
}

struct ProviderWithChild {
    child_token: Mutex<Option<CancellationToken>>,
}

impl KernelModelProvider for ProviderWithChild {
    async fn complete(
        &self,
        _: KernelModelRequest<'_>,
        ctx: CallContext,
    ) -> Result<ModelReply, ModelFailure> {
        // 模拟已委托到子操作的能力调用，观察令牌是否同步取消。
        *self.child_token.lock().unwrap() = Some(ctx.cancellation_token);
        std::future::pending().await
    }
}

#[tokio::test]
async fn deadline_signals_the_provider_call_token_without_cancelling_parent() {
    let provider = ProviderWithChild {
        child_token: Mutex::new(None),
    };
    let mut ctx = context();
    ctx.limits.provider_timeout = Duration::from_millis(25);
    let gateway = TextGateway::default();
    let mut turn = running(2, 1);
    let result = Kernel::new(&provider, &gateway)
        .run_turn(&mut turn, input(), &ctx)
        .await;
    assert_eq!(result.unwrap_err().category, ErrorCategory::Timeout);
    assert!(
        provider
            .child_token
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .is_cancelled()
    );
    assert!(!ctx.call.cancellation_token.is_cancelled());
}

#[tokio::test]
async fn feeds_tool_result_back_until_final_without_mutating_turn_state() {
    let provider = ScriptedProvider::new([
        reply(tool("call-1"), 7),
        reply(ModelAction::Final("done".into()), 6),
    ]);
    let gateway = TextGateway::default();
    let kernel = Kernel::new(&provider, &gateway);
    let mut turn = running(2, 1);
    let mut ctx = context();
    let observed = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&observed);
    ctx.call.set_transient_sink(move |update| {
        if let TransientUpdate::ToolProgress { operation, phase } = update {
            sink.lock().unwrap().push((operation, phase));
        }
    });
    let outcome = kernel.run_turn(&mut turn, input(), &ctx).await.unwrap();
    assert!(
        matches!(outcome, KernelOutcome::Completed { text, usage } if text == "done" && usage.output_tokens == 13)
    );
    assert!(
        matches!(&provider.requests.lock().unwrap()[1][2], KernelMessage::ToolResult { call_id, feedback: TextToolFeedback::Completed(text) } if call_id == "call-1" && text == "ABC")
    );
    assert_eq!(
        (turn.budget.used_steps, turn.budget.used_tool_calls),
        (2, 1)
    );
    assert_eq!((turn.state, turn.state_version), (TurnState::Running, 2));
    assert_eq!(
        *observed.lock().unwrap(),
        [
            ("uppercase", ToolProgressPhase::Started),
            ("uppercase", ToolProgressPhase::Completed),
        ]
    );
}

#[tokio::test]
async fn resume_rechecks_gateway_and_does_not_charge_a_second_tool_slot() {
    let provider = ScriptedProvider::new([
        reply(tool("call-1"), 7),
        reply(ModelAction::Final("done".into()), 6),
    ]);
    let gateway = TextGateway {
        require_approval: true,
        ..TextGateway::default()
    };
    let kernel = Kernel::new(&provider, &gateway);
    let mut turn = running(2, 1);
    let ctx = context();
    let outcome = kernel.run_turn(&mut turn, input(), &ctx).await.unwrap();
    let KernelOutcome::WaitingApproval {
        approval_id,
        checkpoint,
    } = outcome
    else {
        panic!("expected paused turn");
    };
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    assert_eq!(turn.budget.used_tool_calls, 1);
    let outcome = kernel
        .continue_turn(&mut turn, checkpoint, &ctx)
        .await
        .unwrap();
    assert_eq!(
        *gateway.authorizations.lock().unwrap(),
        [None, Some(approval_id)]
    );
    assert_eq!(turn.budget.used_tool_calls, 1);
    assert!(matches!(outcome, KernelOutcome::Completed { .. }));
}

#[tokio::test]
async fn provider_overrun_retains_usage_and_never_calls_gateway() {
    let provider = ScriptedProvider::new([reply(tool("call-1"), 101)]);
    let gateway = TextGateway::default();
    let mut turn = running(2, 1);
    let error = Kernel::new(&provider, &gateway)
        .run_turn(&mut turn, input(), &context())
        .await
        .unwrap_err();
    assert_eq!(error.category, ErrorCategory::ResourceExhausted);
    assert_eq!(error.usage.output_tokens, 101);
    assert!(gateway.authorizations.lock().unwrap().is_empty());
}

#[tokio::test]
async fn zero_tool_budget_stops_before_gateway() {
    let provider = ScriptedProvider::new([reply(tool("call-1"), 1)]);
    let gateway = TextGateway::default();
    let mut turn = running(2, 0);
    let error = Kernel::new(&provider, &gateway)
        .run_turn(&mut turn, input(), &context())
        .await
        .unwrap_err();
    assert_eq!(error.category, ErrorCategory::ResourceExhausted);
    assert!(gateway.authorizations.lock().unwrap().is_empty());
}

#[tokio::test]
async fn duplicate_model_call_id_is_rejected_before_second_dispatch() {
    let provider = ScriptedProvider::new([reply(tool("call-1"), 1), reply(tool("call-1"), 1)]);
    let gateway = TextGateway::default();
    let mut turn = running(3, 3);
    let error = Kernel::new(&provider, &gateway)
        .run_turn(&mut turn, input(), &context())
        .await
        .unwrap_err();
    assert_eq!(error.category, ErrorCategory::Conflict);
    assert_eq!(*gateway.authorizations.lock().unwrap(), [None]);
}

struct PendingProvider;
impl KernelModelProvider for PendingProvider {
    async fn complete(
        &self,
        _: KernelModelRequest<'_>,
        _: CallContext,
    ) -> Result<ModelReply, ModelFailure> {
        std::future::pending().await
    }
}

#[tokio::test]
async fn enforces_provider_deadline_before_total_deadline() {
    let mut ctx = context();
    ctx.limits.provider_timeout = Duration::from_millis(25);
    let gateway = TextGateway::default();
    let mut turn = running(2, 1);
    let kernel = Kernel::new(&PendingProvider, &gateway);
    let result = tokio::time::timeout(
        Duration::from_secs(1),
        kernel.run_turn(&mut turn, input(), &ctx),
    )
    .await
    .unwrap();
    assert_eq!(result.unwrap_err().category, ErrorCategory::Timeout);
}

#[tokio::test]
async fn cancellation_ends_a_pending_provider_call() {
    let ctx = context();
    let gateway = TextGateway::default();
    let mut turn = running(2, 1);
    let token = turn.cancellation_token();
    let kernel = Kernel::new(&PendingProvider, &gateway);
    let (result, ()) = tokio::join!(kernel.run_turn(&mut turn, input(), &ctx), async {
        tokio::time::sleep(Duration::from_millis(25)).await;
        token.cancel();
    });
    assert_eq!(result.unwrap_err().category, ErrorCategory::Cancelled);
}

#[tokio::test]
async fn approval_checkpoint_cannot_change_scope_or_budget() {
    let provider = ScriptedProvider::new([reply(tool("call-1"), 2)]);
    let gateway = TextGateway {
        require_approval: true,
        ..TextGateway::default()
    };
    let kernel = Kernel::new(&provider, &gateway);
    let mut turn = running(2, 1);
    let mut ctx = context();
    let KernelOutcome::WaitingApproval { checkpoint, .. } =
        kernel.run_turn(&mut turn, input(), &ctx).await.unwrap()
    else {
        panic!("expected paused turn");
    };
    ctx.call.subject_id = "other".into();
    ctx.limits.max_tokens += 1;
    let error = kernel
        .continue_turn(&mut turn, checkpoint, &ctx)
        .await
        .unwrap_err();
    assert_eq!(error.category, ErrorCategory::Conflict);
    assert_eq!(gateway.authorizations.lock().unwrap().len(), 1);
}
