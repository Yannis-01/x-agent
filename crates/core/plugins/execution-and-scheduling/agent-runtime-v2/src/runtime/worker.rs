use super::*;
use std::sync::Weak;
use tokio::sync::Notify;

/// A worker retains its instance only while servicing a run. Notifications are
/// durable across an idle transition, including the first publication.
pub(super) async fn work<F: LoopFactory + 'static>(
    instance: Weak<Instance<F::Handle>>,
    wake: Arc<Notify>,
    factory: Arc<F>,
) where
    F::Handle: 'static,
{
    loop {
        wake.notified().await;
        loop {
            let Some(instance) = instance.upgrade() else {
                return;
            };
            let input = {
                let mut state = instance.state.lock().unwrap();
                let closing = state.closing;
                let Some(active) = state.active.as_mut() else {
                    if closing { return } else { break }
                };
                let identity = &instance.context.identity;
                LoopInput {
                    runtime_id: identity.runtime_id.clone(),
                    session_id: identity.session_id.clone(),
                    agent_instance_id: identity.agent_instance_id.clone(),
                    submission_id: active.submission.clone(),
                    run_id: active.run.clone(),
                    prompt: active
                        .prompt
                        .take()
                        .expect("single worker owns each prompt"),
                    cancellation: active.cancellation.clone(),
                    agent_context: instance.context.clone(),
                }
            };
            let task = tokio::spawn(execute(instance.clone(), factory.clone(), input));
            let result = task.await.unwrap_or(Err(AgentError::WorkerFaulted));
            settle(&instance, result);
        }
    }
}

async fn execute<F: LoopFactory + 'static>(
    instance: Arc<Instance<F::Handle>>,
    factory: Arc<F>,
    input: LoopInput,
) -> Result<Option<LoopReport>, AgentError>
where
    F::Handle: 'static,
{
    if input.cancellation.is_cancelled() {
        return Ok(None);
    }
    let handle = Arc::new(
        factory
            .create(input)
            .map_err(|_| AgentError::LoopCreateFailed)?,
    );
    {
        let mut state = instance.state.lock().unwrap();
        let active = state.active.as_mut().expect("worker owns active run");
        if active.cancellation.is_cancelled() {
            return Ok(None);
        }
        active.handle = Some(handle.clone());
        instance.publish(&mut state);
    }
    Ok(Some(handle.run().await))
}

fn settle<H: LoopHandle + 'static>(
    instance: &Instance<H>,
    result: Result<Option<LoopReport>, AgentError>,
) {
    let mut state = instance.state.lock().unwrap();
    let active = state.active.take().expect("only worker settles active run");
    let identity = &instance.context.identity;
    let mut errors = Vec::new();
    let outcome = match result {
        Ok(None) => SubmissionOutcome::CancelledBeforeStart,
        Ok(Some(report))
            if report.run_id == active.run
                && report.submission_id == active.submission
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
            SubmissionOutcome::Executed(RunReport {
                run_id: report.run_id,
                outcome: report.outcome,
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
    instance.record(
        &mut state,
        SubmissionReport {
            submission_id: active.submission,
            run_id: Some(active.run),
            outcome,
            abort_requested: active.abort_requested,
            errors,
        },
    );
    if state.fault.is_some() {
        instance.drain_queue(&mut state, NotProcessedReason::Faulted);
    } else if let Some(reason) = failed {
        instance.drain_queue(&mut state, reason);
    } else if let Some(next) = state.queue.pop_front() {
        instance.start(&mut state, next);
    }
    instance.publish(&mut state);
}
