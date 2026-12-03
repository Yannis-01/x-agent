//! 每个实例拥有一个 worker。它负责取出活动输入、等待 Loop 和结算 FIFO 队列。

use super::instance::{InstanceLifecycle, RunStage};
use super::*;
use std::sync::Weak;
use tokio::sync::Notify;

/// 空闲时通过弱引用等待唤醒，运行时独占该输入；每次 Loop 的 panic 由子任务边界捕获。
pub(super) async fn run_worker<F: LoopFactory + 'static>(
    instance: Weak<AgentInstance<F::Handle>>,
    worker_wakeup: Arc<Notify>,
    loop_factory: Arc<F>,
    conversation_history: Option<ConversationHistory>,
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
            let input = {
                let mut state = agent_instance.state.lock().unwrap();
                let lifecycle = state.lifecycle;
                let Some(active_run) = state.active_run.as_mut() else {
                    if lifecycle == InstanceLifecycle::Active {
                        break;
                    } else {
                        return;
                    }
                };
                let identity = &agent_instance.agent_context.identity;
                LoopInput {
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
                    agent_context: agent_instance.agent_context.clone(),
                }
            };
            let dialogue = conversation_history
                .as_ref()
                .map(|history| (history, input.prompt.text.clone()));
            let task = tokio::spawn(execute_run(
                agent_instance.clone(),
                loop_factory.clone(),
                input,
            ));
            let result = task.await.unwrap_or(Err(AgentError::WorkerFaulted));
            settle_run(&agent_instance, result, dialogue);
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
    let observed_status = loop_handle.status();
    {
        let mut state = agent_instance.state.lock().unwrap();
        let active_run = state.active_run.as_mut().expect("worker owns active run");
        if active_run.cancellation_token.is_cancelled() {
            return Ok(None);
        }
        active_run.stage = RunStage::Running;
        active_run.loop_handle = Some(loop_handle.clone());
        active_run.observed_loop_status = Some(observed_status);
        agent_instance.publish_snapshot(&mut state);
    }
    Ok(Some(loop_handle.run().await))
}

/// 核对报告的全部身份及清理结果，在一次加锁内交付终态并决定是否启动队首。
fn settle_run<H: LoopHandle + 'static>(
    agent_instance: &AgentInstance<H>,
    result: Result<Option<LoopReport>, AgentError>,
    dialogue: Option<(&ConversationHistory, String)>,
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
    let identity = &agent_instance.agent_context.identity;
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
            let safe_exit = report.cleanup.completed
                && report.cleanup.safe_to_release
                && report.cleanup.errors.is_empty();
            if !safe_exit {
                state.fault = Some(AgentError::InstanceFaulted)
            }
            // 提交下一条输入前，公开对话的上下文必须已包含本次成功问答。
            if safe_exit
                && report.outcome == LoopOutcome::Completed
                && let (Some((history, prompt)), Some(reply)) = (dialogue, &report.reply)
            {
                history.record(&identity.session_id, prompt, reply.clone());
            }
            SubmissionOutcome::Executed(RunReport {
                run_id: report.run_id,
                outcome: report.outcome,
                reply: report.reply,
                stop_reason: report.stop_reason,
                turn_count: report.turns.len(),
                usage: report.usage,
                safe_exit,
                errors: report.errors,
            })
        }
        Err(AgentError::LoopCreateFailed) => {
            errors.push(AgentError::LoopCreateFailed);
            SubmissionOutcome::NotProcessed(NotProcessedReason::StartFailed)
        }
        other => {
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
    agent_instance.record_settlement(
        &mut state,
        SubmissionReport {
            submission_id: active_run.submission_id,
            run_id: Some(active_run.run_id),
            outcome,
            abort_requested: active_run.abort_requested,
            errors,
        },
    );
    if state.fault.is_some() {
        agent_instance.settle_pending_inputs(&mut state, NotProcessedReason::Faulted);
    } else if let Some(reason) = failed {
        agent_instance.settle_pending_inputs(&mut state, reason);
    } else if let Some(next_input) = state.pending_inputs.pop_front() {
        agent_instance.begin_run(&mut state, next_input);
    }
    agent_instance.publish_snapshot(&mut state);
}
