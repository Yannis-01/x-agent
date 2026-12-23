//! 每个实例拥有一个 worker。它负责取出活动输入、等待 Loop 和结算 FIFO 队列。

use super::instance::{InstanceLifecycle, InstanceState, RunStage};
use super::state::{Action, AgentAction, LoopAction};
use super::*;
use crate::v2::observation::{Observation, outcome_name};
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use cordis_plugin_sdk::Event as _;
use session_state_contracts::SessionStatus;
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
            let retired = agent_instance.ctx.is_cancelled();
            let (input, principal, observation) = {
                let mut state = agent_instance.state.lock().unwrap();
                let lifecycle = state.lifecycle;
                // 代次已退役或隔离时不消费首项，但仍须结束已登记的 Run。
                let faulted = state.fault.is_some();
                if retired || faulted {
                    let pending = state
                        .active_run
                        .as_mut()
                        .and_then(|run| run.pending_observation.take());
                    drop(state);
                    if let Some(observation) = pending {
                        observation.finish(if faulted { "failed" } else { "interrupted" });
                    }
                    return;
                }
                if state.active_run.is_none() {
                    if lifecycle == InstanceLifecycle::Active {
                        break;
                    } else {
                        return;
                    }
                }
                let active_run = state
                    .active_run
                    .as_mut()
                    .expect("checked active run before borrowing it");
                let observation = active_run.pending_observation.take();
                let agent_context = Arc::new(agent_instance.agent_context(&active_run.options));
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
                (input, active_run.principal.clone(), observation)
            };
            if let Err(error) = recovery::checkpoint(
                &agent_instance.ctx,
                &input.session_id,
                &input.submission_id,
                Some(&input.run_id),
                RecoveryPhase::Running,
            ) {
                // 结算成“会话不可用”之前留下检查点失败的提交标识：运行报告只带稳定错误码。
                agent_telemetry::event!(
                    Warn,
                    "session_unavailable",
                    session_id = input.session_id.as_str(),
                );
                tracing::warn!(
                    target: crate::LOG_TARGET,
                    session_id = input.session_id.as_str(),
                    agent_id = input.agent_context.agent_id.as_str(),
                    submission_id = input.submission_id.as_str(),
                    reason = "run_checkpoint_failed",
                    "error.type" = error.code(),
                    "session_unavailable"
                );
                settle_run(
                    &agent_instance,
                    Err(AgentError::SessionUnavailable),
                    observation,
                )
                .await;
                continue;
            }
            use core_runtime_services::llm::profiles::{PROFILE_IDENTITY, with_profile};
            let pin = input
                .agent_context
                .extras
                .as_ref()
                .and_then(|extras| extras.get(PROFILE_IDENTITY)?.as_str())
                .map(|profile| (input.session_id.as_str().to_owned(), profile.to_owned()));
            let run_id = input.run_id.clone();
            let cancel = input.cancellation.clone();
            // 只绑定本次子任务；常驻 worker 和后续队首不继承旧 Run 或最后一轮。
            let execution = execute_run(agent_instance.clone(), loop_factory.clone(), input);
            let routed = core_runtime_services::llm::with_model_route_principal(
                principal,
                with_profile(pin, execution),
            );
            let root = observation.as_ref().map(Observation::context);
            let mut task = tokio::spawn(agent_observation::in_turn(root, routed));
            // State 只发本次 Run 的取消信号。Loop 即使不监听令牌也要收到中断并交回报告。
            let completed = tokio::select! {
                biased;
                _ = cancel.cancelled() => None,
                result = &mut task => Some(result),
            };
            // 也覆盖检查取消后、读取任务结果前两者同时就绪的情况。
            if cancel.is_cancelled() {
                agent_instance.on_run_cancelled(&run_id);
            }
            let joined = match completed {
                Some(result) => result,
                None => task.await,
            };
            let result = joined.unwrap_or(Err(AgentError::WorkerFaulted));
            settle_run(&agent_instance, result, observation).await;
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
    agent_instance.publish_transitions(&outcomes, change);
    // 通知型事件：Loop 即将开始，业务订阅方按会话与提交标识归因，读取实例上下文
    // （含受理时冻结的呈现快照）自行处理。并行分发等待订阅方完成，但订阅方错误不阻断 Loop。
    let loop_start = ev::AgentLoopStart {
        session_id,
        submission_id,
        agent_context: (*agent_context).clone(),
    };
    let _ = agent_instance
        .ctx
        .parallel::<ev::AgentLoopStartEvent>(
            ev::EventEnvelope::now(ev::AgentLoopStartEvent::NAME, loop_start)
                .with_source(ev::SOURCE)
                .with_session_id(agent_instance.session_id.to_string())
                .with_visibility(ev::AgentLoopStartEvent::VISIBILITY),
        )
        .await;
    Ok(Some(loop_handle.run().await))
}

/// 先关闭接收、核对写入，再交付报告。询问续推期间不持有任何锁。
async fn settle_run<H: LoopHandle + 'static>(
    instance: &AgentInstance<H>,
    result: Result<Option<LoopReport>, AgentError>,
    observation: Option<Observation>,
) {
    let (id, turn, safe) = {
        let _serial = instance.serial.lock().unwrap();
        let mut state = instance.state.lock().unwrap();
        let run = state.active_run.as_mut().expect("worker owns active run");
        run.input_open = false;
        run.stage = RunStage::Finishing;
        run.loop_handle = None;
        let safe = match &result {
            Ok(Some(report)) => {
                report.run_id == run.run_id
                    && report.submission_id == run.submission_id
                    && report.session_id == instance.session_id
                    && report.runtime_id == instance.identity.runtime_id
                    && report.agent_instance_id == instance.identity.agent_instance_id
                    && report.cleanup.completed
                    && report.cleanup.safe_to_release
                    && report.cleanup.errors.is_empty()
            }
            Ok(None) | Err(AgentError::LoopCreateFailed) => true,
            _ => false,
        };
        (run.run_id.clone(), run.in_flight_turn.clone(), safe)
    };
    if safe
        && let Some(turn) = turn
        && let Err(error) = instance.confirm_steers(&id, &turn)
    {
        instance.fault(error);
    }
    {
        let _serial = instance.serial.lock().unwrap();
        if safe && let Err(error) = instance.return_unwritten() {
            instance.fault(error);
        }
    }
    checkpoint_terminal(instance, &id, safe, matches!(result, Ok(Some(_))));
    let (settled, lease, faulted) = {
        let _serial = instance.serial.lock().unwrap();
        let empty = queue_api::call(&instance.ctx, |api| api.list(&instance.session_id))
            .is_ok_and(|q| q.items.is_empty());
        let mut state = instance.state.lock().unwrap();
        let settled = deliver_outcome(instance, &mut state, result);
        let lease = if empty {
            instance.take_continuation_lease(&mut state, settled.executed.as_ref())
        } else {
            None
        };
        (settled, lease, state.fault.is_some())
    };
    // 报告已校验并交付。续推询问和 FIFO 重领均发生在本次 Run 结束之后。
    if let Some(observation) = observation {
        observation.finish(if faulted {
            "failed"
        } else {
            outcome_name(&settled.facts.loop_outcome)
        });
    }
    let answer = match lease {
        Some((lease, finish)) => Some(instance.ask_continuation(lease, finish).await),
        None => None,
    };
    let settlement = {
        let _serial = instance.serial.lock().unwrap();
        if let Err(error) = finish_session(instance, &id, answer.as_ref()) {
            instance.fault(error);
        }
        if instance.state.lock().unwrap().fault.is_some() {
            let ids = instance
                .state
                .lock()
                .unwrap()
                .report_waiters
                .keys()
                .cloned()
                .collect::<Vec<_>>();
            for id in ids {
                instance.settle_unwritten(id, NotProcessedReason::Faulted);
            }
        }
        let mut state = instance.state.lock().unwrap();
        conclude(instance, &mut state, settled, answer.as_ref())
    };
    instance.publish_settlement(&settlement);
}

/// 结束旧槽位前复核续推与 FIFO。只有确认没有遗留占用才允许 Idle。
fn finish_session<H: LoopHandle + 'static>(
    instance: &AgentInstance<H>,
    id: &RunId,
    answer: Option<&super::instance::ContinuationAnswer>,
) -> Result<(), AgentError> {
    {
        let state = instance.state.lock().unwrap();
        if state.fault.is_some() {
            return Ok(());
        }
        if !state
            .active_run
            .as_ref()
            .is_some_and(|run| &run.run_id == id)
        {
            return Err(AgentError::StaleInstance);
        }
    }
    if let Some(answer) = answer
        && queue_api::call(&instance.ctx, |api| api.list(&instance.session_id))?
            .items
            .is_empty()
    {
        let candidate = instance.resolve_continuation(&mut instance.state.lock().unwrap(), answer);
        if let Some(data) = candidate {
            let id = data.submission_id.clone();
            instance
                .state
                .lock()
                .unwrap()
                .report_waiters
                .insert(id.clone(), watch::channel(None).0);
            if let Err(e) = instance.enqueue(Arc::new(data)) {
                instance.state.lock().unwrap().report_waiters.remove(&id);
                return Err(e);
            }
        }
    }
    let status = queue_api::call(&instance.ctx, |api| api.get_status(&instance.session_id))?.status;
    instance.transition(status, SessionStatus::Idle)?;
    instance.state.lock().unwrap().active_run = None;
    // 在同一串行区重查队首。仅 State 领取成功才能衔接下一 Run。
    instance.drive_ready()
}

/// 在实例数据锁和调度串行区之外写终态，未接管的后续输入保持原检查点。
fn checkpoint_terminal<H: LoopHandle + 'static>(
    instance: &AgentInstance<H>,
    id: &RunId,
    safe: bool,
    executed: bool,
) {
    let (submissions, phase) = {
        let state = instance.state.lock().unwrap();
        let Some(run) = state.active_run.as_ref().filter(|run| &run.run_id == id) else {
            return;
        };
        let phase = if !safe || state.fault.is_some() {
            RecoveryPhase::NeedsReview
        } else if executed && run.first_written && !run.abort_requested {
            RecoveryPhase::Finished
        } else {
            RecoveryPhase::Cancelled
        };
        let submissions = std::iter::once(&run.submission_id)
            .chain(&run.consumed_steers)
            .cloned()
            .collect::<Vec<_>>();
        (submissions, phase)
    };
    for submission in submissions {
        if let Err(error) = recovery::checkpoint(
            &instance.ctx,
            &instance.session_id,
            &submission,
            Some(id),
            phase,
        ) {
            instance.fault(error);
        }
    }
}

/// 第一段写完终态后留下的、第三段还要用的事实。
struct SettledRun {
    /// 本次 Run 的 Loop 报告；没有得到报告时为空。
    executed: Option<RunReport>,
    /// 发布生命周期事件所需的执行事实。
    facts: SettlementFacts,
}

/// 结算第一段（持锁）：核对 Loop 报告并交付已接管输入的终态。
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
    SettledRun {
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

/// 由已复核的活动槽位推进状态机，采集结算事件后在锁外发布。
/// 进入过续推占位时沿用询问开始时的 Loop Finish，不重复提交。
fn conclude<H: LoopHandle + 'static>(
    agent_instance: &AgentInstance<H>,
    state: &mut InstanceState<H>,
    settled: SettledRun,
    answer: Option<&super::instance::ContinuationAnswer>,
) -> events::RunSettlement {
    let has_pending = state.active_run.is_some();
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
    events::RunSettlement {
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
    }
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
