//! 每个实例拥有一个 worker。它负责取出活动输入、等待 Loop 和结算 FIFO 队列。

use super::instance::{InstanceLifecycle, RunStage};
use super::state::{Action, AgentAction, LoopAction};
use super::*;
use crate::v2::queue::events as queue_events;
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
            let task = tokio::spawn(core_runtime_services::llm::with_model_route_principal(
                principal,
                execute_run(agent_instance.clone(), loop_factory.clone(), input),
            ));
            let result = task.await.unwrap_or(Err(AgentError::WorkerFaulted));
            settle_run(&agent_instance, result);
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
    Ok(Some(loop_handle.run().await))
}

/// 核对报告的全部身份及清理结果，在一次加锁内交付终态并决定是否启动队首。
fn settle_run<H: LoopHandle + 'static>(
    agent_instance: &AgentInstance<H>,
    result: Result<Option<LoopReport>, AgentError>,
) {
    let mut state = agent_instance.state.lock().unwrap();
    // 结算前先推进阶段：run() 已返回但终态尚未交付。
    if let Some(active_run) = state.active_run.as_mut() {
        active_run.stage = RunStage::Finishing;
    }
    let active_run = state
        .active_run
        .take()
        .expect("only worker settles active run");
    let identity = &agent_instance.identity;
    let run_id = active_run.run_id.clone();
    let submission_id = active_run.submission_id.clone();
    let abort_requested = active_run.abort_requested;
    let consumed_steers = active_run.consumed_steers;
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
            if report.run_id == active_run.run_id
                && report.submission_id == active_run.submission_id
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
                // 记录首条消息标识的接入在后续任务里完成；终态报告里暂不提供。
                first_message_id: None,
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
            &mut state,
            SubmissionReport {
                submission_id: steer,
                run_id: Some(run_id.clone()),
                outcome,
                abort_requested,
                errors: errors.clone(),
            },
        );
    }
    agent_instance.record_settlement(
        &mut state,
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
    if let Some(input) = state.steer.take_first() {
        state.followup.insert_ordered(input);
    }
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
    let mut notifications = Vec::new();
    let session_id = agent_instance.session_id.to_string();
    if state.fault.is_some() {
        if agent_instance.settle_pending_inputs(&mut state, NotProcessedReason::Faulted) {
            notifications.push(queue_events::QueueEvent::Snapshot(
                queue_events::empty_snapshot(&session_id),
            ));
        }
    } else if let Some(reason) = failed {
        if agent_instance.settle_pending_inputs(&mut state, reason) {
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
        agent_instance.begin_run(&mut state, next_input);
    }
    let has_pending = state.active_run.is_some() || !state.followup.is_empty();
    let facts = state::InstanceFacts {
        active_run: state.active_run.is_some(),
    };
    // 收尾状态机：关闭排空时先把状态归一到 Disposing；有 Loop 用 Loop Finish，
    // 没有启动过 Loop（创建失败/启动前取消）走内部完成路径。迁移同时写回 status。
    if state.lifecycle == InstanceLifecycle::Closing {
        state::enter_draining(&mut state.agent_state, facts);
    }
    let finishing = state.agent_state.loop_status != LoopStatus::Idle
        && matches!(
            state.agent_state.agent_status,
            AgentStatus::Running | AgentStatus::Aborting | AgentStatus::Disposing
        );
    let transition = if finishing {
        agent_instance.advance(&mut state, Action::Loop(LoopAction::Finish), has_pending)
    } else {
        state::complete_run(&mut state.agent_state, has_pending, facts);
        None
    };
    let status_change = agent_instance.publish_state(&mut state);
    let agent_state_after = state.agent_state;
    let settlement = events::RunSettlement {
        identity: agent_instance.identity.clone(),
        run_id,
        outcome: loop_outcome,
        stop_reason,
        abort_requested,
        errors: report_errors,
        agent_error: state.fault,
        transition,
        status_change,
        agent_state_after,
    };
    drop(state);
    queue_events::emit(&agent_instance.ctx, &notifications);
    agent_instance.publish_settlement(&settlement);
}
