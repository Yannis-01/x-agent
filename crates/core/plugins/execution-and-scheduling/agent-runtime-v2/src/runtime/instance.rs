use super::*;
use std::{
    collections::{HashMap, VecDeque},
    sync::Weak,
};
use tokio::{
    sync::{Mutex as AsyncMutex, Notify},
    task::JoinHandle,
    time::Instant,
};

pub(super) struct Accepted {
    pub id: SubmissionId,
    pub prompt: Prompt,
}
pub(super) struct Active<H> {
    pub run: RunId,
    pub submission: SubmissionId,
    pub cancellation: CancellationToken,
    pub prompt: Option<Prompt>,
    pub handle: Option<Arc<H>>,
    pub abort_requested: bool,
}
pub(super) struct State<H> {
    pub closing: bool,
    pub closed: bool,
    pub fault: Option<AgentError>,
    pub active: Option<Active<H>>,
    pub queue: VecDeque<Accepted>,
    pub history: VecDeque<(Instant, SubmissionReport)>,
    pub waiters: HashMap<SubmissionId, watch::Sender<Option<SubmissionReport>>>,
    pub submissions: u64,
    pub runs: u64,
    pub version: u64,
}
pub(super) struct Instance<H: LoopHandle> {
    pub context: Arc<AgentContext>,
    options: AgentOptions,
    pub config: Arc<RuntimeConfig>,
    pub state: Mutex<State<H>>,
    pub updates: watch::Sender<AgentSnapshot>,
    wake: Arc<Notify>,
    worker: AsyncMutex<Option<JoinHandle<()>>>,
}

impl<H: LoopHandle + 'static> Instance<H> {
    pub fn new<F: LoopFactory<Handle = H> + 'static>(
        identity: AgentIdentity,
        generation: u64,
        options: AgentOptions,
        config: Arc<RuntimeConfig>,
        factory: Arc<F>,
    ) -> Arc<Self> {
        let context = Arc::new(AgentContext {
            identity: identity.clone(),
            generation,
            agent_id: options.agent_id.clone(),
            parent_agent_id: options.parent_agent_id.clone(),
            agent_name: options.agent_name.clone(),
            agent_type: options.agent_type.clone(),
            system_prompt: options.system_prompt.clone(),
            extras: options.extras.clone(),
            model: options.model.clone().expect("normalized model"),
            tool_policy: options.tool_policy.clone().expect("normalized policy"),
        });
        let wake = Arc::new(Notify::new());
        let updates = watch::channel(AgentSnapshot {
            identity,
            status: AgentStatus::Idle,
            active_run: None,
            loop_status: None,
            abort_requested: false,
            queued_inputs: 0,
            version: 0,
        })
        .0;
        Arc::new_cyclic(|weak: &Weak<Self>| {
            let worker = tokio::spawn(worker::work(weak.clone(), wake.clone(), factory));
            Self {
                context,
                options,
                config,
                state: Mutex::new(State {
                    closing: false,
                    closed: false,
                    fault: None,
                    active: None,
                    queue: VecDeque::new(),
                    history: VecDeque::new(),
                    waiters: HashMap::new(),
                    submissions: 0,
                    runs: 0,
                    version: 0,
                }),
                updates,
                wake,
                worker: AsyncMutex::new(Some(worker)),
            }
        })
    }
    pub fn check_admission(&self, options: &AgentOptions) -> Result<(), AgentError> {
        self.state.lock().unwrap().check_open()?;
        if options != &self.options {
            return Err(AgentError::AgentOptionsConflict);
        }
        Ok(())
    }
    pub fn submit(&self, prompt: Prompt) -> Result<RunAgentReceipt, AgentError> {
        let mut state = self.state.lock().unwrap();
        state.check_open()?;
        if state.active.is_some() && state.queue.len() >= self.config.max_pending_inputs {
            return Err(AgentError::QueueFull);
        }
        state.submissions += 1;
        let instance_id = self.context.identity.agent_instance_id.clone();
        let submission_id = SubmissionId::new(format!("{instance_id}-s{}", state.submissions));
        let accepted = Accepted {
            id: submission_id.clone(),
            prompt,
        };
        let disposition = if state.active.is_none() {
            RunDisposition::Started {
                run_id: self.start(&mut state, accepted),
            }
        } else {
            state.queue.push_back(accepted);
            RunDisposition::Queued {
                position: state.queue.len(),
            }
        };
        self.publish(&mut state);
        self.wake.notify_one();
        Ok(RunAgentReceipt {
            submission_id,
            instance_id,
            disposition,
        })
    }
    pub fn start(&self, state: &mut State<H>, input: Accepted) -> RunId {
        state.runs += 1;
        let run = RunId::new(format!(
            "{}-r{}",
            self.context.identity.agent_instance_id, state.runs
        ));
        state.active = Some(Active {
            run: run.clone(),
            submission: input.id,
            cancellation: CancellationToken::new(),
            prompt: Some(input.prompt),
            handle: None,
            abort_requested: false,
        });
        run
    }
    pub fn publish(&self, state: &mut State<H>) {
        let active = state.active.as_ref();
        let abort_requested = active.is_some_and(|a| a.abort_requested);
        let status = if state.closed {
            AgentStatus::Disposed
        } else if state.closing {
            AgentStatus::Disposing
        } else if state.fault.is_some() {
            AgentStatus::Faulted
        } else if abort_requested {
            AgentStatus::Interrupting
        } else if active.is_some() {
            AgentStatus::Running
        } else {
            AgentStatus::Idle
        };
        state.version += 1;
        self.updates.send_replace(AgentSnapshot {
            identity: self.context.identity.clone(),
            status,
            active_run: active.map(|a| a.run.clone()),
            loop_status: active.and_then(|a| a.handle.as_ref()).map(|_| {
                if abort_requested {
                    LoopStatus::Interrupting
                } else {
                    LoopStatus::Running
                }
            }),
            abort_requested,
            queued_inputs: state.queue.len(),
            version: state.version,
        });
    }
    pub fn snapshot(&self) -> AgentSnapshot {
        let (mut snapshot, handle) = {
            let state = self.state.lock().unwrap();
            (
                self.updates.borrow().clone(),
                state.active.as_ref().and_then(|a| a.handle.clone()),
            )
        };
        if let Some(handle) = handle {
            let loop_status = handle.status();
            if snapshot.status == AgentStatus::Running && loop_status == LoopStatus::Interrupting {
                snapshot.status = AgentStatus::Interrupting;
            }
            snapshot.loop_status = Some(loop_status)
        }
        snapshot
    }
    pub fn record(&self, state: &mut State<H>, report: SubmissionReport) {
        if let Some(waiters) = state.waiters.remove(&report.submission_id) {
            waiters.send_replace(Some(report.clone()));
        }
        self.prune(state);
        if state.history.len() >= self.config.outcome_capacity {
            state.history.pop_front();
        }
        state.history.push_back((Instant::now(), report));
    }
    pub fn prune(&self, state: &mut State<H>) {
        while state
            .history
            .front()
            .is_some_and(|(at, _)| at.elapsed() >= self.config.outcome_retention)
        {
            state.history.pop_front();
        }
    }
    pub fn drain_queue(&self, state: &mut State<H>, reason: NotProcessedReason) {
        while let Some(input) = state.queue.pop_front() {
            self.record(
                state,
                SubmissionReport {
                    submission_id: input.id,
                    run_id: None,
                    outcome: SubmissionOutcome::NotProcessed(reason.clone()),
                    abort_requested: false,
                    errors: Vec::new(),
                },
            );
        }
    }
    pub fn request_abort(&self, expected: Option<&RunId>) -> Result<AbortReceipt, AgentError> {
        let mut state = self.state.lock().unwrap();
        if state.closed {
            return Err(AgentError::Disposed);
        }
        if state.closing {
            return Err(AgentError::Closing);
        }
        let instance_id = self.context.identity.agent_instance_id.clone();
        let active = state.active.as_mut();
        let run_id = active.as_ref().map(|a| a.run.clone());
        let (disposition, handle) = match active {
            _ if expected.is_some() && expected != run_id.as_ref() => {
                (AbortDisposition::StaleRun, None)
            }
            None => (AbortDisposition::NotRunning, None),
            Some(a) if a.abort_requested => (AbortDisposition::AlreadyInterrupting, None),
            Some(a) => {
                a.abort_requested = true;
                (AbortDisposition::Accepted, a.interrupt())
            }
        };
        if disposition == AbortDisposition::Accepted {
            self.publish(&mut state);
        }
        drop(state);
        if let Some(handle) = handle {
            handle.abort();
        }
        Ok(AbortReceipt {
            instance_id,
            run_id,
            disposition,
        })
    }
    pub fn begin_close(&self, mode: ShutdownMode) {
        let mut state = self.state.lock().unwrap();
        if state.closed {
            return;
        }
        state.closing = true;
        let handle = if mode == ShutdownMode::AbortActive {
            self.drain_queue(&mut state, NotProcessedReason::Closing);
            state
                .active
                .as_mut()
                .filter(|a| !a.cancellation.is_cancelled())
                .and_then(Active::interrupt)
        } else {
            None
        };
        self.publish(&mut state);
        self.wake.notify_one();
        drop(state);
        if let Some(handle) = handle {
            handle.abort();
        }
    }
    pub async fn join(&self) -> Result<(), AgentError> {
        timeout(self.config.drain_timeout, async {
            let mut task = self.worker.lock().await;
            if let Some(join) = task.as_mut() {
                join.await.map_err(|_| AgentError::WorkerFaulted)?;
                task.take();
            }
            let mut state = self.state.lock().unwrap();
            if !state.closed {
                state.closed = true;
                self.publish(&mut state);
            }
            Ok(())
        })
        .await
        .map_err(|_| AgentError::CleanupTimeout)?
    }
}
impl<H> State<H> {
    fn check_open(&self) -> Result<(), AgentError> {
        if self.closed {
            Err(AgentError::Disposed)
        } else if self.closing {
            Err(AgentError::Closing)
        } else if self.fault.is_some() {
            Err(AgentError::InstanceFaulted)
        } else {
            Ok(())
        }
    }
}
impl<H> Active<H> {
    fn interrupt(&mut self) -> Option<Arc<H>> {
        self.cancellation.cancel();
        self.handle.clone()
    }
}
impl<H: LoopHandle> Drop for Instance<H> {
    fn drop(&mut self) {
        self.wake.notify_one()
    }
}
