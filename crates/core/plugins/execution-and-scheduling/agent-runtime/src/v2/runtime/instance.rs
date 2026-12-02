//! 实例锁同时保护活动 Run、等待队列和结果索引，业务执行和 join 在锁外进行。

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

/// 输入受理时即可获得 SubmissionId，排队期间尚未分配 RunId。
pub(super) struct Accepted {
    pub id: SubmissionId,
    pub prompt: Prompt,
    /// 宿主借用型服务的派发通道。
    pub scoped: Option<ScopedDispatch>,
}
/// 活动槽位先保留输入，再绑定 Loop 句柄，因此排队转运行时也能取消。
pub(super) struct Active<H> {
    pub run: RunId,
    pub submission: SubmissionId,
    pub cancellation: CancellationToken,
    pub prompt: Option<Prompt>,
    /// 进入活动槽后由唯一 worker 取走。
    pub scoped: Option<ScopedDispatch>,
    pub scoped_running: bool,
    pub handle: Option<Arc<H>>,
    pub abort_requested: bool,
}
/// 同一临界区维护 FIFO、活动槽和终态记录，避免提交者观察到半完成的切换。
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
/// 持有不可变实例上下文、状态订阅和唯一 worker。
pub(super) struct Instance<H: LoopHandle> {
    pub context: Arc<AgentContext>,
    pub slot: SessionSlot,
    options: AgentOptions,
    pub config: Arc<RuntimeConfig>,
    pub state: Mutex<State<H>>,
    pub updates: watch::Sender<AgentSnapshot>,
    wake: Arc<Notify>,
    worker: AsyncMutex<Option<JoinHandle<()>>>,
}

impl<H: LoopHandle + 'static> Instance<H> {
    /// 为新代次构造上下文，用弱引用启动 worker，避免两个对象相互持有。
    pub fn new<F: LoopFactory<Handle = H> + 'static>(
        identity: AgentIdentity,
        slot: SessionSlot,
        generation: u64,
        options: AgentOptions,
        config: Arc<RuntimeConfig>,
        factory: Arc<F>,
        conversation: Option<ConversationHistory>,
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
            let worker = tokio::spawn(worker::work(
                weak.clone(),
                wake.clone(),
                factory,
                conversation,
            ));
            Self {
                context,
                slot,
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
    /// 拒绝正在关闭、故障或配置与本代次不符的请求。
    pub fn check_admission(&self, options: &AgentOptions) -> Result<(), AgentError> {
        self.state.lock().unwrap().check_open()?;
        if options != &self.options {
            return Err(AgentError::AgentOptionsConflict);
        }
        Ok(())
    }
    /// 原子分配提交标识，并在返回回执前预留活动位置或加入队尾。
    pub fn submit(
        &self,
        prompt: Prompt,
        scoped: Option<ScopedDispatch>,
    ) -> Result<RunAgentReceipt, AgentError> {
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
            scoped,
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
    /// 输入占用活动位置时才分配新的 RunId 和独立的取消令牌。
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
            scoped: input.scoped,
            scoped_running: false,
            handle: None,
            abort_requested: false,
        });
        run
    }
    /// 在状态锁内推导快照并推进版本，关闭和故障优先于运行态。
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
            loop_status: active
                .filter(|a| a.handle.is_some() || a.scoped_running)
                .map(|_| {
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
    /// 先复制实例状态，再在锁外读取外部 Loop 句柄的实时状态。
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
    /// 先将终态交给已注册的等待者，再按容量与时间策略保留历史。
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
    /// 按写入顺序移除超过保留时限的终态。
    pub fn prune(&self, state: &mut State<H>) {
        while state
            .history
            .front()
            .is_some_and(|(at, _)| at.elapsed() >= self.config.outcome_retention)
        {
            state.history.pop_front();
        }
    }
    /// 逐项结算尚未分配 RunId 的输入，唤醒相应等待者。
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
    /// 锁内确认目标并标记请求，再在锁外调用 Loop 的取消入口。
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
    /// 关闭受理门禁。立即关闭需结算队列并取消当前 Run，平滑关闭由 worker 排空。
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
    /// 在目录锁保护下关闭空闲持久代次，唤醒 worker 使其退出。
    pub fn retire_idle(&self) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.closing
            || state.fault.is_some()
            || state.active.is_some()
            || !state.queue.is_empty()
        {
            return false;
        }
        state.closing = true;
        state.closed = true;
        self.publish(&mut state);
        self.wake.notify_one();
        true
    }
    /// 等待同一个 worker 退出；超时保留任务句柄，便于后续重试。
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
