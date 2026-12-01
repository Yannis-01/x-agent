mod context;
mod engine;
mod extensions;
mod phases;

pub use context::LoopContext;
pub use core_contracts::execution_and_scheduling::{
    Continuation, LoopEvent, LoopLimits, Phase, PhaseResult, TurnData,
};
pub use extensions::{CleanupListener, HookFuture, LoopExtension};

use crate::delegates::EmptyDelegates;
use core_contracts::execution_and_scheduling::*;
use std::sync::{Arc, Mutex};

pub type DefaultLoopFactory = EngineFactory<EmptyDelegates, EmptyDelegates, EmptyDelegates>;

pub struct EngineFactory<C, M, T> {
    context: Arc<C>,
    model: Arc<M>,
    tools: Arc<T>,
    extensions: Vec<Arc<dyn LoopExtension>>,
    limits: LoopLimits,
}
impl<C, M, T> Clone for EngineFactory<C, M, T> {
    fn clone(&self) -> Self {
        Self {
            context: self.context.clone(),
            model: self.model.clone(),
            tools: self.tools.clone(),
            extensions: self.extensions.clone(),
            limits: self.limits.clone(),
        }
    }
}
impl Default for DefaultLoopFactory {
    fn default() -> Self {
        Self::new(EmptyDelegates, EmptyDelegates, EmptyDelegates)
    }
}
impl<C, M, T> EngineFactory<C, M, T> {
    pub fn new(context: C, model: M, tools: T) -> Self {
        Self {
            context: Arc::new(context),
            model: Arc::new(model),
            tools: Arc::new(tools),
            extensions: Vec::new(),
            limits: LoopLimits::default(),
        }
    }
    pub fn with_limits(mut self, limits: LoopLimits) -> Self {
        self.limits = limits;
        self
    }
    pub fn with_extension(mut self, extension: Arc<dyn LoopExtension>) -> Self {
        self.extensions.push(extension);
        self.extensions.sort_by_key(|e| e.priority());
        self
    }
}
impl<C: ContextAssemblyDelegate, M: ModelRequestDelegate, T: ToolExecutionDelegate> LoopFactory
    for EngineFactory<C, M, T>
{
    type Handle = EngineHandle<C, M, T>;
    fn create(&self, input: LoopInput) -> Result<Self::Handle, LoopCreateError> {
        Ok(EngineHandle {
            input,
            engine: self.clone(),
            control: Mutex::new(Control {
                status: LoopStatus::Idle,
                sealed: false,
                abort_requested: false,
                turn_count: 0,
            }),
        })
    }
}
struct Control {
    status: LoopStatus,
    sealed: bool,
    abort_requested: bool,
    turn_count: u32,
}
pub struct EngineHandle<C, M, T> {
    input: LoopInput,
    engine: EngineFactory<C, M, T>,
    control: Mutex<Control>,
}

impl<C: ContextAssemblyDelegate, M: ModelRequestDelegate, T: ToolExecutionDelegate> LoopHandle
    for EngineHandle<C, M, T>
{
    fn run_id(&self) -> &RunId {
        &self.input.run_id
    }
    fn status(&self) -> LoopStatus {
        self.control.lock().unwrap().status
    }
    fn snapshot(&self) -> LoopSnapshot {
        let c = self.control.lock().unwrap();
        LoopSnapshot {
            run_id: self.input.run_id.clone(),
            status: c.status,
            turn_count: c.turn_count,
        }
    }
    fn abort(&self) -> AbortResult {
        let mut c = self.control.lock().unwrap();
        match c.status {
            LoopStatus::Interrupting => AbortResult::AlreadyStopping,
            LoopStatus::Idle if !c.sealed => AbortResult::Rejected,
            LoopStatus::Running if !c.sealed => {
                c.status = LoopStatus::Interrupting;
                c.abort_requested = true;
                self.input.cancellation.cancel();
                AbortResult::Accepted
            }
            _ => AbortResult::AlreadyCompleted,
        }
    }
    async fn run(&self) -> LoopReport {
        {
            let mut control = self.control.lock().unwrap();
            if control.sealed || control.status != LoopStatus::Idle {
                let mut r = LoopContext::new(self.input.clone(), self.engine.limits.clone()).report;
                r.outcome = LoopOutcome::Failed;
                r.cleanup = CleanupReport::default();
                r.errors.push(LoopError {
                    turn_id: None,
                    phase: ErrorPhase::LoopStart,
                    reason: LoopErrorReason::HandleAlreadyStarted,
                    retryable: false,
                    message: "loop handle already started".to_owned(),
                });
                return r;
            }
            control.status = LoopStatus::Running;
        }
        let mut ctx = LoopContext::new(self.input.clone(), self.engine.limits.clone());
        let token = self.input.cancellation.clone();
        let deadline = ctx.deadline;
        let execution = self.execute(&mut ctx);
        if let Some(deadline) = deadline {
            tokio::pin!(execution);
            tokio::select! {
                () = &mut execution => {},
                () = tokio::time::sleep_until(deadline) => {
                    token.cancel();
                    execution.await;
                }
            }
        } else {
            execution.await;
        }
        ctx.report
    }
}

impl<C: ContextAssemblyDelegate, M: ModelRequestDelegate, T: ToolExecutionDelegate>
    EngineHandle<C, M, T>
{
    async fn execute(&self, ctx: &mut LoopContext) {
        self.engine.run_turns(ctx, &self.control).await;
        ctx.stopped();
        let listeners = std::mem::take(&mut ctx.cleanup);
        let token = &self.input.cancellation;
        let run_id = &self.input.run_id;
        let mut cleaned = token.is_cancelled();
        if cleaned {
            self.control.lock().unwrap().status = LoopStatus::Interrupting;
            ctx.record_cleanup(engine::run_cleanup(&listeners, run_id).await);
        }

        // A Loop End observer may await cancellation or resource cleanup. Keep
        // polling it and the cleanup listeners when cancellation arrives here.
        let (end_ok, late_report) = {
            let end = self.engine.event(LoopEvent::LoopEnd, ctx);
            tokio::pin!(end);
            tokio::select! {
                ok=&mut end => (ok,None),
                ()=token.cancelled(), if !cleaned => {
                    self.control.lock().unwrap().status=LoopStatus::Interrupting;
                    let (ok,report)=tokio::join!(end,engine::run_cleanup(&listeners,run_id));
                    (ok,Some(report))
                }
            }
        };
        if let Some(report) = late_report {
            ctx.record_cleanup(report);
            cleaned = true;
        }
        if !end_ok {
            ctx.fatal = true;
        }
        // Atomically close admission for abort and claim cleanup if the
        // observer and a final abort became ready on the same poll.
        let (cancelled, explicit_abort) = {
            let mut control = self.control.lock().unwrap();
            ctx.stopped();
            control.sealed = true;
            let cancelled = token.is_cancelled();
            if cancelled {
                control.status = LoopStatus::Interrupting;
            }
            (cancelled, control.abort_requested)
        };
        if cancelled && !cleaned {
            ctx.record_cleanup(engine::run_cleanup(&listeners, run_id).await);
        }
        ctx.report.outcome = if explicit_abort
            || (cancelled && ctx.report.stop_reason != Some(StopReason::MaxDuration))
        {
            LoopOutcome::Interrupted
        } else if ctx.fatal {
            LoopOutcome::Failed
        } else if ctx.report.stop_reason.is_some() {
            LoopOutcome::Stopped
        } else {
            LoopOutcome::Completed
        };
        self.control.lock().unwrap().status = LoopStatus::Idle;
    }
}
