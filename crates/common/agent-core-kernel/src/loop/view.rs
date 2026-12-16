//! 从 RunStore 已提交事实重建 Run 投影（恢复唯一依据）。
//!
//! 易失 LoopContext 不跨进程充当恢复证据：驱动每次推进都从事实重建
//! 最新回复、每个 call 的准备／审批／permit／结果与终态。

use agent_core_spec::agent_kernel::{
    ApprovalRef, ApprovalResolution, CallId, Digest, DurableFact, ExecutionPermit, FactEnvelope,
    FactId, KernelError, KernelErrorCode, OutcomeResolved, RunId, RunTerminal, Timestamp,
    ToolOutcome,
};
use agent_core_spec::agent_kernel::{HistoryQuery, LoadRun, RunState, RunStore};
use agent_core_spec::{ApprovalId, TurnId};

/// 一个 call 的持久准备结果（CallPrepared 事实的语义字段）。
#[derive(Clone, Debug)]
pub(crate) struct PreparedData {
    pub tool_name: String,
    pub final_args: serde_json::Value,
    pub args_digest: Digest,
    pub tool_binding_digest: Digest,
}

/// 一个 call 的唯一基础结果（存在性＋屏障证据）。
#[derive(Clone, Debug)]
pub(crate) struct OutcomeData {
    pub result_digest: Digest,
    pub permit_id: Option<agent_core_spec::agent_kernel::PermitId>,
}

/// 最新回复中一个 call 槽的持久状态投影。
#[derive(Clone, Debug)]
pub(crate) struct CallView {
    pub call_id: CallId,
    pub prepared: Option<PreparedData>,
    pub approval: Option<ApprovalRef>,
    pub approval_resolution: Option<ApprovalResolution>,
    pub permit: Option<ExecutionPermit>,
    pub outcome: Option<OutcomeData>,
    pub resolved: Option<OutcomeResolved>,
}

impl CallView {
    fn new(call_id: CallId) -> Self {
        Self {
            call_id,
            prepared: None,
            approval: None,
            approval_resolution: None,
            permit: None,
            outcome: None,
            resolved: None,
        }
    }

    /// 是否已有唯一基础结果（闭合）。
    pub(crate) fn closed(&self) -> bool {
        self.outcome.is_some()
    }

    /// 是否已跨门但无基础结果。
    pub(crate) fn crossed_without_outcome(&self) -> bool {
        self.permit.is_some() && self.outcome.is_none()
    }
}

/// 一个 Run 的已提交事实投影。
#[derive(Clone, Debug, Default)]
pub(crate) struct RunView {
    pub facts: Vec<FactEnvelope>,
    pub terminal: Option<RunTerminal>,
    pub latest_reply: Option<FactEnvelope>,
    pub reply_count: u64,
    pub used_tokens: u64,
    pub admitted_at: Option<Timestamp>,
    /// 接纳时持久化的用户输入（恢复来源）。
    pub admitted_input: Option<String>,
    /// 最新回复持久化的完整工具意图。
    pub reply_intents: Vec<agent_core_spec::agent_kernel::ToolCallIntent>,
    /// 最新回复的 call 槽（按回复内顺序）。
    pub calls: Vec<CallView>,
    /// 所有已发起 call 的持久结果（含 Denied/Cancelled/OutcomeUnknown）。
    pub all_call_outcomes: Vec<(CallId, ToolOutcome)>,
    pub waiting_approval: Option<ApprovalId>,
    /// 已持久化的取消请求（恢复/接管时据此收束，不依赖易失取消令牌）。
    pub cancel_requested: bool,
    /// 本 Run 是否曾被恢复过。`RunResumed` 只由对外恢复入口写入，首次接纳不会产生，
    /// 因此它是「不是首次启动」的耐久依据：同一逻辑 Run 的恢复不重新执行启动钩子。
    pub resumed_before: bool,
}

impl RunView {
    /// 最新回复的 fact_id（屏障 reply_fact_id）。
    pub(crate) fn reply_fact_id(&self) -> Option<FactId> {
        self.latest_reply
            .as_ref()
            .map(|reply| reply.fact_id.clone())
    }
}

/// 有界分页读取一个 Run 的全部已提交事实。
pub(crate) async fn read_history(
    store: &dyn RunStore,
    turn_id: &TurnId,
    run_id: &RunId,
) -> Result<Vec<FactEnvelope>, KernelError> {
    read_history_filtered(store, turn_id, Some(run_id)).await
}

/// 有界分页读取 Turn 域逻辑历史（跨 Run）；run_id=None 表示整个 Turn。
pub(crate) async fn read_history_filtered(
    store: &dyn RunStore,
    turn_id: &TurnId,
    run_id: Option<&RunId>,
) -> Result<Vec<FactEnvelope>, KernelError> {
    let mut facts: Vec<FactEnvelope> = Vec::new();
    let mut after = None;
    loop {
        let page = store
            .history(HistoryQuery {
                turn_id: turn_id.clone(),
                run_id: run_id.cloned(),
                after_commit_seq: after,
                limit: 256,
            })
            .await?;
        facts.try_reserve(page.facts.len()).map_err(|_| {
            KernelError::new(
                KernelErrorCode::ResourceExhausted,
                "unable to allocate the history projection",
            )
        })?;
        facts.extend(page.facts);
        match page.next {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    Ok(facts)
}

/// 读取一致快照并重建 RunView。
pub(crate) async fn read_view(
    store: &dyn RunStore,
    turn_id: &TurnId,
    run_id: &RunId,
) -> Result<RunView, KernelError> {
    let snapshot = store
        .load(LoadRun {
            turn_id: turn_id.clone(),
            run_id: run_id.clone(),
        })
        .await?;
    let facts = read_history(store, turn_id, run_id).await?;
    let mut view = RunView {
        terminal: match snapshot.state {
            RunState::Terminated(terminal) => Some(terminal),
            _ => None,
        },
        facts,
        ..RunView::default()
    };
    for envelope in &view.facts {
        match &envelope.fact {
            DurableFact::RunAdmitted { input, .. } => {
                view.admitted_at = Some(envelope.occurred_at.clone());
                view.admitted_input = Some(input.clone());
            }
            DurableFact::ModelResponseCommitted { usage, .. } => {
                view.reply_count = view.reply_count.checked_add(1).ok_or_else(|| {
                    KernelError::new(KernelErrorCode::ResourceExhausted, "reply counter overflow")
                })?;
                let reply_tokens = usage
                    .input_tokens
                    .checked_add(usage.output_tokens)
                    .ok_or_else(|| {
                        KernelError::new(KernelErrorCode::ResourceExhausted, "usage overflow")
                    })?;
                view.used_tokens = view.used_tokens.checked_add(reply_tokens).ok_or_else(|| {
                    KernelError::new(KernelErrorCode::ResourceExhausted, "usage overflow")
                })?;
                view.latest_reply = Some(envelope.clone());
            }
            DurableFact::RunTerminal { terminal } => view.terminal = Some(*terminal),
            DurableFact::CancelRequested { .. } => view.cancel_requested = true,
            DurableFact::RunResumed { .. } => view.resumed_before = true,
            DurableFact::WaitingExternal { approval_id } => {
                view.waiting_approval = Some(approval_id.clone());
            }
            DurableFact::ApprovalResolved { approval_id, .. } => {
                if view.waiting_approval.as_ref() == Some(approval_id) {
                    view.waiting_approval = None;
                }
            }
            DurableFact::ToolOutcomeCommitted {
                call_id, outcome, ..
            } => {
                view.all_call_outcomes
                    .push((call_id.clone(), outcome.clone()));
            }
            _ => {}
        }
    }
    // 最新回复的 call 槽。
    if let Some(reply) = &view.latest_reply
        && let DurableFact::ModelResponseCommitted {
            calls, tool_calls, ..
        } = &reply.fact
    {
        view.calls = calls.iter().cloned().map(CallView::new).collect();
        view.reply_intents = tool_calls.clone();
    }
    for envelope in &view.facts {
        let call_id = match &envelope.fact {
            DurableFact::CallPrepared { call_id, .. }
            | DurableFact::ToolOutcomeCommitted { call_id, .. } => Some(call_id.clone()),
            DurableFact::ApprovalPending { approval } => Some(approval.call_id.clone()),
            DurableFact::ApprovalResolved { approval_id, .. } => view
                .calls
                .iter()
                .find(|call| {
                    call.approval
                        .as_ref()
                        .is_some_and(|approval| &approval.approval_id == approval_id)
                })
                .map(|call| call.call_id.clone()),
            DurableFact::ExecutionPermitted { permit } => Some(permit.call_id.clone()),
            DurableFact::OutcomeResolved(resolved) => Some(resolved.call_id.clone()),
            _ => None,
        };
        let Some(call_id) = call_id else { continue };
        let Some(slot) = view.calls.iter_mut().find(|call| call.call_id == call_id) else {
            continue;
        };
        match &envelope.fact {
            DurableFact::CallPrepared {
                tool_name,
                final_args,
                args_digest,
                tool_binding_digest,
                ..
            } => {
                slot.prepared = Some(PreparedData {
                    tool_name: tool_name.clone(),
                    final_args: final_args.clone(),
                    args_digest: args_digest.clone(),
                    tool_binding_digest: tool_binding_digest.clone(),
                });
            }
            DurableFact::ApprovalPending { approval } => {
                slot.approval = Some(approval.clone());
            }
            DurableFact::ApprovalResolved {
                approval_id,
                resolution,
            } => {
                if slot.approval.as_ref().map(|a| &a.approval_id) == Some(approval_id) {
                    slot.approval_resolution = Some(resolution.clone());
                }
            }
            DurableFact::ExecutionPermitted { permit } => {
                slot.permit = Some(permit.clone());
            }
            DurableFact::ToolOutcomeCommitted {
                permit_id,
                outcome: _,
                result_digest,
                ..
            } => {
                slot.outcome = Some(OutcomeData {
                    result_digest: result_digest.clone(),
                    permit_id: permit_id.clone(),
                });
            }
            DurableFact::OutcomeResolved(resolved) => {
                slot.resolved = Some(resolved.clone());
            }
            _ => {}
        }
    }
    Ok(view)
}

/// Turn 域装配校验投影：跨 Run 的已提交事实与 call 结果。
pub(crate) struct TurnProjection {
    pub fact_ids: std::collections::HashSet<FactId>,
    pub call_outcomes: Vec<(CallId, ToolOutcome)>,
}

/// 读取 Turn 域逻辑历史，构建装配完整性校验投影（M4）。
pub(crate) async fn read_turn_projection(
    store: &dyn RunStore,
    turn_id: &TurnId,
) -> Result<TurnProjection, KernelError> {
    let facts = read_history_filtered(store, turn_id, None).await?;
    let mut fact_ids = std::collections::HashSet::new();
    let mut call_outcomes = Vec::new();
    for envelope in &facts {
        fact_ids.insert(envelope.fact_id.clone());
        if let DurableFact::ToolOutcomeCommitted {
            call_id, outcome, ..
        } = &envelope.fact
        {
            call_outcomes.push((call_id.clone(), outcome.clone()));
        }
    }
    Ok(TurnProjection {
        fact_ids,
        call_outcomes,
    })
}
