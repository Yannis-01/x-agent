//! 每个实例拥有一个 worker。它负责取出活动输入、等待 Loop 和结算 FIFO 队列。

use super::instance::{InstanceLifecycle, InstanceState, RunStage};
use super::state::{Action, AgentAction, LoopAction};
use super::*;
use crate::v2::envelope::envelope;
use crate::v2::queue::events as queue_events;
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use cordis_plugin_sdk::Event as _;
use std::sync::Weak;
use tokio::sync::Notify;

/// 空闲时通过弱引用等待唤醒，运行时独占该输入；每次 Loop 的 panic 由子任务边界捕获。
pub(super) async fn run_worker<F: LoopFactory + 'static>(
    instance: Weak<AgentInstance<F::Handle>>,
    worker_wakeup: Arc<Notify>,
    loop_factory: Arc<F>,
) where
    F::Handle: 'static,
{
    loop {
        worker_wakeup.notified().await;
        loop {
            let Some(agent_instance) = instance.upgrade() else {
                return;
            };
            // 插件代次已退役时不再消费输入；代次清理会另行唤醒并等待 worker。
            if agent_instance.ctx.is_cancelled() {
                return;
            }
            let (input, principal) = {
                let mut state = agent_instance.state.lock().unwrap();
                let lifecycle = state.lifecycle;
                if state.active_run.is_none() {
                    if lifecycle == InstanceLifecycle::Active {
                        break;
                    } else {
                        return;
                    }
                }
                // 每次 Run 开始时按当前生效配置现拼一份上下文：准入阶段刷新的配置从这里起生效。
                let agent_context = Arc::new(agent_instance.agent_context(&state.options));
                let active_run = state
                    .active_run
                    .as_mut()
                    .expect("checked active run before borrowing it");
                let identity = &agent_instance.identity;
                // Run 结束后的续推询问把这个上下文原样交给监听器。
                active_run.agent_context = Some(Arc::clone(&agent_context));
                let input = LoopInput {
                    is_mute: active_run.is_mute.then_some(true),
                    runtime_id: identity.runtime_id.clone(),
                    session_id: identity.session_id.clone(),
                    agent_instance_id: identity.agent_instance_id.clone(),
                    submission_id: active_run.submission_id.clone(),
                    run_id: active_run.run_id.clone(),
                    prompt: active_run
                        .pending_prompt
                        .take()
                        .expect("single worker owns each prompt"),
                    cancellation: active_run.cancellation_token.clone(),
                    agent_context,
                    // 来源和限额随输入受理时确定，由活动 Run 交给 Loop。
                    origin: active_run.origin.clone(),
                    limits: active_run.limits.clone(),
                };
                (input, active_run.principal.clone())
            };
            if recovery::checkpoint(
                &agent_instance.ctx,
                &input.session_id,
                &input.submission_id,
                Some(&input.run_id),
                RecoveryPhase::Running,
            )
            .is_err()
            {
                settle_run(&agent_instance, Err(AgentError::SessionUnavailable)).await;
                continue;
            }
            use core_runtime_services::llm::profiles::{PROFILE_IDENTITY, with_profile};
            let pin = input
                .agent_context
                .extras
                .as_ref()
                .and_then(|extras| extras.get(PROFILE_IDENTITY)?.as_str())
                .map(|profile| (input.session_id.as_str().to_owned(), profile.to_owned()));
            let task = tokio::spawn(core_runtime_services::http_server::RequestContext::scope(
                principal,
                with_profile(
                    pin,
                    execute_run(agent_instance.clone(), loop_factory.clone(), input),
                ),
            ));
            let result = task.await.unwrap_or(Err(AgentError::WorkerFaulted));
            settle_run(&agent_instance, result).await;
        }
    }
}

/// 创建前后分别校验取消状态，发布句柄后才开始驱动 Loop。
async fn execute_run<F: LoopFactory + 'static>(
    agent_instance: Arc<AgentInstance<F::Handle>>,
    loop_factory: Arc<F>,
    input: LoopInput,
) -> Result<Option<LoopReport>, AgentError>
where
    F::Handle: 'static,
{
    if input.cancellation.is_cancelled() {
        return Ok(None);
    }
    // Loop 开始事件要在输入被工厂拿走之前取出标识与上下文。
    let session_id = input.session_id.clone();
    let submission_id = input.submission_id.clone();
    let agent_context = Arc::clone(&input.agent_context);
    let loop_handle = Arc::new(
        loop_factory
            .create(input)
            .map_err(|_| AgentError::LoopCreateFailed)?,
    );
    let (outcomes, change) = {
        let mut state = agent_instance.state.lock().unwrap();
        let active_run = state.active_run.as_mut().expect("worker owns active run");
        if active_run.cancellation_token.is_cancelled() {
            return Ok(None);
        }
        active_run.stage = RunStage::Running;
        active_run.loop_handle = Some(loop_handle.clone());
        // 先做 Agent 级 Run 校验，再启动 Loop；Disposing 下允许 Graceful 排空已受理的 Run。
        // 队列里还有已受理输入时 Agent 已保持在 Running，不需要重复迁移。
        let mut outcomes = Vec::new();
        if matches!(
            state.agent_state.agent_status,
            AgentStatus::Creating
                | AgentStatus::Idle
                | AgentStatus::Pending
                | AgentStatus::Disposing
        ) {
            outcomes.extend(agent_instance.advance(
                &mut state,
                Action::Agent(AgentAction::Run),
                false,
            ));
        }
        if state.agent_state.agent_status == AgentStatus::Running {
            outcomes.extend(agent_instance.advance(
                &mut state,
                Action::Loop(LoopAction::Run),
                false,
            ));
        }
        let change = agent_instance.publish_state(&mut state);
        (outcomes, change)
    };
    agent_instance.publish_transitions(&outcomes);
    if let Some(change) = change {
        events::emit(
            &agent_instance.ctx,
            &agent_instance.identity,
            &events::project_status_change(&change),
        );
    }
    // 通知型事件：Loop 即将开始，业务订阅方按会话与提交标识归因，读取实例上下文
    // （含受理时冻结的呈现快照）自行处理。并行分发等待订阅方完成，但订阅方错误不阻断 Loop。
    let loop_start = ev::AgentLoopStart {
        session_id,
        submission_id,
        agent_context: (*agent_context).clone(),
    };
    let _ = agent_instance
        .ctx
        .parallel::<ev::AgentLoopStartEvent>(envelope(
            ev::AgentLoopStartEvent::NAME,
            agent_instance.session_id.to_string(),
            loop_start,
        ))
        .await;
    Ok(Some(loop_handle.run().await))
}

/// 核对报告的全部身份及清理结果，交付终态，并在有插件监听时询问是否续推，最后决定是否启动队首。
///
/// 需要询问插件时，结算分三段（设计 3.2 节）：
///
/// 1. 持锁写终态（[`deliver_outcome`]），然后判断是否询问续推。
///    询问则进入占位：刚结束的 Run 留在活动槽位里（阶段为 [`RunStage::Continuing`]），实例因此保持占用。
/// 2. 不持锁发布续推询问。监听器可能异步等待，也可能回头查询 Runtime，不能持锁进行。
/// 3. 持锁复核续推决定并执行，然后处理排队输入、推进状态机（[`conclude`]）。
///
/// 不需要询问时不进入占位：第一段和第三段在同一把锁内连续完成，调用方取到终态时事件已经发出，
/// 与加入续推询问之前相同。
async fn settle_run<H: LoopHandle + 'static>(
    agent_instance: &AgentInstance<H>,
    result: Result<Option<LoopReport>, AgentError>,
) {
    enum Pending {
        /// 没有进入占位：结算已经在同一把锁内完成。
        Done((events::RunSettlement, Vec<queue_events::QueueEvent>)),
        /// 进入占位：等询问返回后做第三段。
        Asking {
            settled: SettledRun,
            lease: super::instance::ContinuationLease,
            /// 进入占位时结束 Loop 的那次状态机迁移；随这次 Run 的结算一起发布。
            finish: events::TransitionOutcome,
        },
    }
    let pending = {
        let mut state = agent_instance.state.lock().unwrap();
        let settled = deliver_outcome(agent_instance, &mut state, result);
        match agent_instance.take_continuation_lease(&mut state, settled.executed.as_ref()) {
            Some((lease, finish)) => Pending::Asking {
                settled,
                lease,
                finish,
            },
            None => Pending::Done(conclude(agent_instance, &mut state, settled, None)),
        }
    };
    let (settlement, notifications) = match pending {
        Pending::Done(concluded) => concluded,
        Pending::Asking {
            settled,
            lease,
            finish,
        } => {
            let answer = agent_instance.ask_continuation(lease, finish).await;
            let mut state = agent_instance.state.lock().unwrap();
            conclude(agent_instance, &mut state, settled, Some(&answer))
        }
    };
    // 队列事件在状态锁外发布：结算的持锁段已结束。
    queue_events::emit(&agent_instance.ctx, &notifications);
    agent_instance.publish_settlement(&settlement);
}

/// 第一段写完终态后留下的、第三段还要用的事实。
struct SettledRun {
    /// 本次 Run 的 Loop 报告；没有得到报告时为空。
    executed: Option<RunReport>,
    /// 本次 Run 失败时排队输入的结算原因。
    failed: Option<NotProcessedReason>,
    facts: SettlementFacts,
}

/// 结算第一段（持锁）：核对 Loop 报告、写终态，并把残留的插队输入转交排队队列。
///
/// 调用方必须持有状态锁，并且刚结束的 Run 仍在活动槽位里；本函数不改动活动槽位。
fn deliver_outcome<H: LoopHandle + 'static>(
    agent_instance: &AgentInstance<H>,
    state: &mut InstanceState<H>,
    result: Result<Option<LoopReport>, AgentError>,
) -> SettledRun {
    // 结算前先推进阶段：run() 已返回但终态尚未交付。
    let active_run = state
        .active_run
        .as_mut()
        .expect("only worker settles active run");
    active_run.stage = RunStage::Finishing;
    let identity = &agent_instance.identity;
    let run_id = active_run.run_id.clone();
    let submission_id = active_run.submission_id.clone();
    let abort_requested = active_run.abort_requested;
    let input_origin = active_run.origin.clone();
    let consumed_steers = std::mem::take(&mut active_run.consumed_steers);
    let consumed_steer_count = consumed_steers.len();
    let stop_reason = result.as_ref().ok().and_then(|report| {
        report
            .as_ref()
            .and_then(|report| report.stop_reason.clone())
    });
    let mut loop_outcome = LoopOutcome::Interrupted;
    let mut report_errors = Vec::new();
    let mut errors = Vec::new();
    let outcome = match result {
        Ok(None) => SubmissionOutcome::CancelledBeforeStart,
        Ok(Some(report))
            if report.run_id == run_id
                && report.submission_id == submission_id
                && report.runtime_id == identity.runtime_id
                && report.session_id == identity.session_id
                && report.agent_instance_id == identity.agent_instance_id =>
        {
            loop_outcome = report.outcome.clone();
            report_errors = report.errors.clone();
            let safe_exit = report.cleanup.completed
                && report.cleanup.safe_to_release
                && report.cleanup.errors.is_empty();
            if !safe_exit {
                state.fault = Some(AgentError::InstanceFaulted)
            }
            SubmissionOutcome::Executed(RunReport {
                run_id: report.run_id,
                outcome: report.outcome,
                reply: report.reply,
                stop_reason: report.stop_reason,
                turn_count: report.turns.len(),
                usage: report.usage,
                first_message_id: report.first_message_id,
                safe_exit,
                errors: report.errors,
            })
        }
        Err(AgentError::LoopCreateFailed) => {
            loop_outcome = LoopOutcome::Failed;
            errors.push(AgentError::LoopCreateFailed);
            SubmissionOutcome::NotProcessed(NotProcessedReason::StartFailed)
        }
        other => {
            loop_outcome = LoopOutcome::Failed;
            let fault = other.err().unwrap_or(AgentError::StaleReport);
            state.fault = Some(fault);
            errors.push(fault);
            SubmissionOutcome::NotProcessed(NotProcessedReason::Faulted)
        }
    };
    let phase = match &outcome {
        SubmissionOutcome::NotProcessed(NotProcessedReason::Faulted) => RecoveryPhase::NeedsReview,
        SubmissionOutcome::Executed(run) if !run.safe_exit => RecoveryPhase::NeedsReview,
        SubmissionOutcome::Executed(_) if !abort_requested => RecoveryPhase::Finished,
        _ => RecoveryPhase::Cancelled,
    };
    for sub in std::iter::once(&submission_id).chain(&consumed_steers) {
        if recovery::checkpoint(
            &agent_instance.ctx,
            &identity.session_id,
            sub,
            Some(&run_id),
            phase,
        )
        .is_err()
        {
            tracing::warn!("execution checkpoint pending reconciliation");
        }
    }
    let failed = match &outcome {
        SubmissionOutcome::Executed(run) if run.outcome == LoopOutcome::Failed => {
            Some(NotProcessedReason::Failed {
                run_id: run.run_id.clone(),
                errors: run.errors.clone(),
            })
        }
        _ => None,
    };
    // 插队输入没有独立的 Run：它们的终态借用消费它们的这次 Run 的报告，
    // 调用方的 `wait(submission_id)` 因此同样能拿到稳定结果。
    for steer in consumed_steers {
        let outcome = match &outcome {
            SubmissionOutcome::Executed(run) => SubmissionOutcome::Executed(run.clone()),
            SubmissionOutcome::NotProcessed(reason) => {
                SubmissionOutcome::NotProcessed(reason.clone())
            }
            SubmissionOutcome::CancelledBeforeStart => SubmissionOutcome::CancelledBeforeStart,
        };
        agent_instance.record_settlement(
            state,
            SubmissionReport {
                submission_id: steer,
                run_id: Some(run_id.clone()),
                outcome,
                abort_requested,
                errors: errors.clone(),
            },
        );
    }
    let executed = match &outcome {
        SubmissionOutcome::Executed(run) => Some(run.clone()),
        _ => None,
    };
    agent_instance.record_settlement(
        state,
        SubmissionReport {
            submission_id,
            run_id: Some(run_id.clone()),
            outcome,
            abort_requested,
            errors,
        },
    );
    // 本轮结束后残留的插队输入：第一条转入排队队列，负责触发下一轮 Run；
    // 其余留在 steer 队列，由下一轮上下文装配阶段的附件收集 waterfall 注入。
    let leftover = state.steer.len();
    state.promote_first_steer();
    if consumed_steer_count > 0 || leftover > 0 {
        // 插队输入的去向：本轮装配消费了几条，还有几条要等下一次 Run 才生效。
        tracing::debug!(
            target: crate::LOG_TARGET,
            session_id = %identity.session_id,
            run_id = %run_id,
            consumed = consumed_steer_count,
            leftover,
            "steer_input_settled"
        );
    }
    SettledRun {
        failed,
        facts: SettlementFacts {
            run_id,
            loop_outcome,
            stop_reason,
            abort_requested,
            report_errors,
            run_usage: executed
                .as_ref()
                .map(|run| run.usage.clone())
                .unwrap_or_default(),
            input_origin,
        },
        executed,
    }
}

/// 结算第三段（持锁）：结束活动槽位里的 Run，处理排队输入，推进状态机，并采集要发布的事实。
///
/// `answer` 是续推询问的答复：有答复时先复核并执行续推，续推的 Run 取代活动槽位里的 Run；
/// 被放弃或没有答复时清空活动槽位。进入过占位时 Loop 已经在占位开始时经状态机结束，
/// 答复里带着那次迁移，这里不再提交 Loop Finish，只把它并入本次结算的事件。
/// 调用方必须持有状态锁，之后在锁外发布事件。
fn conclude<H: LoopHandle + 'static>(
    agent_instance: &AgentInstance<H>,
    state: &mut InstanceState<H>,
    settled: SettledRun,
    answer: Option<&super::instance::ContinuationAnswer>,
) -> (events::RunSettlement, Vec<queue_events::QueueEvent>) {
    match answer {
        Some(answer) if agent_instance.resolve_continuation(state, answer) => {}
        Some(_) => {
            // 续推被放弃：占位用的 Run 结束。询问期间提交的插队输入与第一段同样处理，
            // 第一条转入排队队列，由它触发下一次 Run。
            state.active_run = None;
            state.promote_first_steer();
        }
        None => state.active_run = None,
    }
    let mut notifications = Vec::new();
    let session_id = agent_instance.session_id.to_string();
    if state.fault.is_some() {
        if agent_instance.settle_pending_inputs(state, NotProcessedReason::Faulted) {
            notifications.push(queue_events::QueueEvent::Snapshot(
                queue_events::empty_snapshot(&session_id),
            ));
        }
    } else if let Some(reason) = settled.failed {
        if agent_instance.settle_pending_inputs(state, reason) {
            notifications.push(queue_events::QueueEvent::Snapshot(
                queue_events::empty_snapshot(&session_id),
            ));
        }
    } else if let Some(next_input) = state.followup.pop() {
        // 排队输入开始执行就是出队：先发消费事实，再把它变成新的 Run。
        let consumed = queue_events::consumed(&session_id, std::iter::once(&next_input));
        if !consumed.items.is_empty() {
            notifications.push(queue_events::QueueEvent::Consumed(consumed));
        }
        agent_instance.begin_run(state, next_input);
    }
    let has_pending = state.active_run.is_some() || !state.followup.is_empty();
    let facts = state::InstanceFacts {
        active_run: state.active_run.is_some(),
    };
    // 收尾状态机：关闭排空时先把状态归一到 Disposing；有 Loop 用 Loop Finish，
    // 没有启动过 Loop（创建失败/启动前取消）或已经在占位开始时结束 Loop 的，走内部完成路径。
    if state.lifecycle == InstanceLifecycle::Closing {
        state::enter_draining(&mut state.agent_state, facts);
    }
    let finishing = state.agent_state.loop_status != LoopStatus::Idle
        && matches!(
            state.agent_state.agent_status,
            AgentStatus::Running | AgentStatus::Aborting | AgentStatus::Disposing
        );
    let transition = if finishing {
        agent_instance.advance(state, Action::Loop(LoopAction::Finish), has_pending)
    } else {
        state::complete_run(&mut state.agent_state, has_pending, facts);
        // 进入过占位时，Loop 已在占位开始时经状态机结束：发布那次迁移，不在这里再提交一次。
        // 迁移记录的状态是占位开始时的（实例保持忙）；实例之后落在哪里由这次收尾决定，
        // 所以把迁移后的状态换成收尾后的状态，对外状态的变化由它给出。
        answer.map(|answer| events::TransitionOutcome {
            agent_state: state.agent_state,
            ..answer.finish.clone()
        })
    };
    let status_change = agent_instance.publish_state(state);
    let agent_state_after = state.agent_state;
    let settlement = events::RunSettlement {
        identity: agent_instance.identity.clone(),
        run_id: settled.facts.run_id,
        outcome: settled.facts.loop_outcome,
        stop_reason: settled.facts.stop_reason,
        abort_requested: settled.facts.abort_requested,
        errors: settled.facts.report_errors,
        usage: settled.facts.run_usage,
        input_origin: settled.facts.input_origin,
        agent_error: state.fault,
        transition,
        status_change,
        agent_state_after,
    };
    (settlement, notifications)
}

/// 一次 Run 结算后要随事件发布的事实。
struct SettlementFacts {
    run_id: RunId,
    loop_outcome: LoopOutcome,
    stop_reason: Option<StopReason>,
    abort_requested: bool,
    report_errors: Vec<LoopError>,
    /// 这次 Run 的用量合计；没有得到 Loop 报告时为零。
    run_usage: UsageSummary,
    input_origin: InputOrigin,
}
