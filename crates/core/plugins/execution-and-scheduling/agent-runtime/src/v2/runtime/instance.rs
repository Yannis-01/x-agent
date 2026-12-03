//! 实例锁同时保护活动 Run、等待队列和结果索引，业务执行和 join_worker 在锁外进行。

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
pub(super) struct AcceptedInput {
    pub submission_id: SubmissionId,
    pub prompt: Prompt,
    /// 宿主借用型服务的派发通道。
    pub host_dispatch: Option<HostedRunDispatch>,
}
/// 活动 Run 的内部阶段；只用于迁移与取消判定，不直接对外发布。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RunStage {
    Pending,
    Running,
    Finishing,
}
/// 实例生命周期；关闭与处置优先于故障和运行态。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum InstanceLifecycle {
    Active,
    Closing,
    Closed,
}
/// 活动槽位先保留输入，再绑定 Loop 句柄，因此排队转运行时也能取消。
pub(super) struct ActiveRun<H> {
    pub run_id: RunId,
    pub submission_id: SubmissionId,
    pub stage: RunStage,
    pub cancellation_token: CancellationToken,
    pub pending_prompt: Option<Prompt>,
    /// 进入活动槽后由唯一 worker 取走。
    pub host_dispatch: Option<HostedRunDispatch>,
    pub loop_handle: Option<Arc<H>>,
    pub abort_requested: bool,
    /// 最近一次从真实 Loop 句柄读到的状态，发布时不再凭空合成。
    pub observed_loop_status: Option<LoopStatus>,
}
/// 同一临界区维护 FIFO、活动槽和终态记录，避免提交者观察到半完成的切换。
pub(super) struct InstanceState<H> {
    pub lifecycle: InstanceLifecycle,
    pub fault: Option<AgentError>,
    pub active_run: Option<ActiveRun<H>>,
    pub pending_inputs: VecDeque<AcceptedInput>,
    pub settled_reports: VecDeque<(Instant, SubmissionReport)>,
    pub report_waiters: HashMap<SubmissionId, watch::Sender<Option<SubmissionReport>>>,
    pub next_submission_seq: u64,
    pub next_run_seq: u64,
    pub snapshot_version: u64,
}
/// 持有不可变实例上下文、状态订阅和唯一 worker。
pub(super) struct AgentInstance<H: LoopHandle> {
    pub agent_context: Arc<AgentContext>,
    pub session_lane: SessionLane,
    agent_options: AgentOptions,
    pub runtime_config: Arc<RuntimeConfig>,
    pub state: Mutex<InstanceState<H>>,
    pub snapshot_updates: watch::Sender<AgentSnapshot>,
    worker_wakeup: Arc<Notify>,
    worker_task: AsyncMutex<Option<JoinHandle<()>>>,
}

impl<H: LoopHandle + 'static> AgentInstance<H> {
    /// 为新代次构造上下文，用弱引用启动 worker，避免两个对象相互持有。
    pub fn new<F: LoopFactory<Handle = H> + 'static>(
        identity: AgentIdentity,
        session_lane: SessionLane,
        generation: u64,
        agent_options: AgentOptions,
        runtime_config: Arc<RuntimeConfig>,
        loop_factory: Arc<F>,
        conversation_history: Option<ConversationHistory>,
    ) -> Arc<Self> {
        let agent_context = Arc::new(AgentContext {
            identity: identity.clone(),
            generation,
            agent_id: agent_options.agent_id.clone(),
            parent_agent_id: agent_options.parent_agent_id.clone(),
            agent_name: agent_options.agent_name.clone(),
            agent_type: agent_options.agent_type.clone(),
            system_prompt: agent_options.system_prompt.clone(),
            extras: agent_options.extras.clone(),
            model: agent_options.model.clone().expect("normalized model"),
            tool_policy: agent_options
                .tool_policy
                .clone()
                .expect("normalized policy"),
        });
        let worker_wakeup = Arc::new(Notify::new());
        let snapshot_updates = watch::channel(AgentSnapshot {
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
            let worker_task = tokio::spawn(worker::run_worker(
                weak.clone(),
                worker_wakeup.clone(),
                loop_factory,
                conversation_history,
            ));
            Self {
                agent_context,
                session_lane,
                agent_options,
                runtime_config,
                state: Mutex::new(InstanceState {
                    lifecycle: InstanceLifecycle::Active,
                    fault: None,
                    active_run: None,
                    pending_inputs: VecDeque::new(),
                    settled_reports: VecDeque::new(),
                    report_waiters: HashMap::new(),
                    next_submission_seq: 0,
                    next_run_seq: 0,
                    snapshot_version: 0,
                }),
                snapshot_updates,
                worker_wakeup,
                worker_task: AsyncMutex::new(Some(worker_task)),
            }
        })
    }
    /// 拒绝正在关闭、故障或配置与本代次不符的请求。
    pub fn check_acceptance(&self, options: &AgentOptions) -> Result<(), AgentError> {
        self.state.lock().unwrap().ensure_accepting()?;
        if options != &self.agent_options {
            return Err(AgentError::AgentOptionsConflict);
        }
        Ok(())
    }
    /// Returns the lifecycle error that currently prevents accepting input.
    /// `None` means the instance is still active; the caller decides whether a
    /// missing/failed lane is stale.
    pub(super) fn current_admission_error(&self) -> Option<AgentError> {
        self.state.lock().unwrap().ensure_accepting().err()
    }
    /// 原子分配提交标识，并在返回回执前预留活动位置或加入队尾。
    pub fn accept_input(
        &self,
        prompt: Prompt,
        host_dispatch: Option<HostedRunDispatch>,
    ) -> Result<RunAgentReceipt, AgentError> {
        let mut state = self.state.lock().unwrap();
        state.ensure_accepting()?;
        if state.active_run.is_some()
            && state.pending_inputs.len() >= self.runtime_config.max_pending_inputs
        {
            return Err(AgentError::QueueFull);
        }
        state.next_submission_seq += 1;
        let instance_id = self.agent_context.identity.agent_instance_id.clone();
        let submission_id =
            SubmissionId::new(format!("{instance_id}-s{}", state.next_submission_seq));
        let input = AcceptedInput {
            submission_id: submission_id.clone(),
            prompt,
            host_dispatch,
        };
        let disposition = if state.active_run.is_none() {
            RunDisposition::Started {
                run_id: self.begin_run(&mut state, input),
            }
        } else {
            state.pending_inputs.push_back(input);
            RunDisposition::Queued {
                position: state.pending_inputs.len(),
            }
        };
        self.publish_snapshot(&mut state);
        self.worker_wakeup.notify_one();
        Ok(RunAgentReceipt {
            submission_id,
            instance_id,
            disposition,
        })
    }
    /// 输入占用活动位置时才分配新的 RunId 和独立的取消令牌。
    pub fn begin_run(&self, state: &mut InstanceState<H>, input: AcceptedInput) -> RunId {
        state.next_run_seq += 1;
        let run_id = RunId::new(format!(
            "{}-r{}",
            self.agent_context.identity.agent_instance_id, state.next_run_seq
        ));
        state.active_run = Some(ActiveRun {
            run_id: run_id.clone(),
            submission_id: input.submission_id,
            stage: RunStage::Pending,
            cancellation_token: CancellationToken::new(),
            pending_prompt: Some(input.prompt),
            host_dispatch: input.host_dispatch,
            loop_handle: None,
            abort_requested: false,
            observed_loop_status: None,
        });
        tracing::info!(
            target: "codeagent_observability",
            run_id = ?run_id,
            stage = "pending",
            "run stage changed"
        );
        run_id
    }
    /// 在状态锁内推导快照并推进版本，关闭和故障优先于运行态。
    pub fn publish_snapshot(&self, state: &mut InstanceState<H>) {
        let active_run = state.active_run.as_ref();
        let abort_requested = active_run.is_some_and(|run| run.abort_requested);
        let loop_interrupting = active_run
            .is_some_and(|run| run.observed_loop_status == Some(LoopStatus::Interrupting));
        let status = match state.lifecycle {
            InstanceLifecycle::Closed => AgentStatus::Disposed,
            InstanceLifecycle::Closing => AgentStatus::Disposing,
            InstanceLifecycle::Active if state.fault.is_some() => AgentStatus::Faulted,
            InstanceLifecycle::Active if abort_requested || loop_interrupting => {
                AgentStatus::Interrupting
            }
            InstanceLifecycle::Active if active_run.is_some() => AgentStatus::Running,
            InstanceLifecycle::Active => AgentStatus::Idle,
        };
        state.snapshot_version += 1;
        self.snapshot_updates.send_replace(AgentSnapshot {
            identity: self.agent_context.identity.clone(),
            status,
            active_run: active_run.map(|run| run.run_id.clone()),
            loop_status: active_run.and_then(|run| run.observed_loop_status),
            abort_requested,
            queued_inputs: state.pending_inputs.len(),
            version: state.snapshot_version,
        });
    }
    /// 在锁外读取外部 Loop 句柄的实时状态；缓存变化时发布一次，未变化时返回当前已发布快照。
    pub fn snapshot(&self) -> AgentSnapshot {
        let (mut published, active_ref) = {
            let state = self.state.lock().unwrap();
            (
                self.snapshot_updates.borrow().clone(),
                state
                    .active_run
                    .as_ref()
                    .map(|run| (run.run_id.clone(), run.loop_handle.clone())),
            )
        };
        if let Some((run_id, Some(loop_handle))) = active_ref {
            let loop_status = loop_handle.status();
            {
                let mut state = self.state.lock().unwrap();
                let changed = state
                    .active_run
                    .as_mut()
                    .filter(|run| run.run_id == run_id)
                    .is_some_and(|run| {
                        let changed = run.observed_loop_status != Some(loop_status);
                        run.observed_loop_status = Some(loop_status);
                        changed
                    });
                if changed {
                    self.publish_snapshot(&mut state);
                }
            }
            // 无论是否发布，都返回此刻已发布的快照，避免把旧版本的观测附上新的 Loop 状态。
            published = self.snapshot_updates.borrow().clone();
        }
        published
    }
    /// 先将终态交给已注册的等待者，再按容量与时间策略保留历史。
    pub fn record_settlement(&self, state: &mut InstanceState<H>, report: SubmissionReport) {
        if let Some(waiters) = state.report_waiters.remove(&report.submission_id) {
            waiters.send_replace(Some(report.clone()));
        }
        self.prune_expired_reports(state);
        if state.settled_reports.len() >= self.runtime_config.outcome_capacity {
            state.settled_reports.pop_front();
        }
        state.settled_reports.push_back((Instant::now(), report));
    }
    /// 按写入顺序移除超过保留时限的终态。
    pub fn prune_expired_reports(&self, state: &mut InstanceState<H>) {
        while state
            .settled_reports
            .front()
            .is_some_and(|(at, _)| at.elapsed() >= self.runtime_config.outcome_retention)
        {
            state.settled_reports.pop_front();
        }
    }
    /// 逐项结算尚未分配 RunId 的输入，唤醒相应等待者。
    pub fn settle_pending_inputs(&self, state: &mut InstanceState<H>, reason: NotProcessedReason) {
        while let Some(input) = state.pending_inputs.pop_front() {
            self.record_settlement(
                state,
                SubmissionReport {
                    submission_id: input.submission_id,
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
        match state.lifecycle {
            InstanceLifecycle::Closed => return Err(AgentError::Disposed),
            InstanceLifecycle::Closing => return Err(AgentError::Closing),
            InstanceLifecycle::Active => {}
        }
        let instance_id = self.agent_context.identity.agent_instance_id.clone();
        let logged_run_id = state.active_run.as_ref().map(|run| run.run_id.clone());
        let logged_stage = state.active_run.as_ref().map(|run| match run.stage {
            RunStage::Pending => "pending",
            RunStage::Running => "running",
            RunStage::Finishing => "finishing",
        });
        let logged_has_loop_handle = state
            .active_run
            .as_ref()
            .is_some_and(|run| run.loop_handle.is_some());
        let logged_already_aborting = state
            .active_run
            .as_ref()
            .is_some_and(|run| run.abort_requested);
        let active_run = state.active_run.as_mut();
        let run_id = active_run.as_ref().map(|run| run.run_id.clone());
        let (disposition, loop_handle) = match active_run {
            _ if expected.is_some() && expected != run_id.as_ref() => {
                (AbortDisposition::StaleRun, None)
            }
            None => (AbortDisposition::NotRunning, None),
            Some(run) if run.abort_requested => (AbortDisposition::AlreadyInterrupting, None),
            Some(run) => {
                run.abort_requested = true;
                let loop_handle = match run.stage {
                    RunStage::Pending => {
                        run.cancellation_token.cancel();
                        None
                    }
                    RunStage::Running => {
                        run.observed_loop_status = Some(LoopStatus::Interrupting);
                        run.interrupt()
                    }
                    RunStage::Finishing => None,
                };
                (AbortDisposition::Accepted, loop_handle)
            }
        };
        tracing::info!(
            target: "codeagent_observability",
            run_id = ?logged_run_id,
            stage = ?logged_stage,
            has_loop_handle = logged_has_loop_handle,
            already_aborting = logged_already_aborting,
            disposition = ?disposition,
            "request abort evaluated"
        );
        if disposition == AbortDisposition::Accepted {
            self.publish_snapshot(&mut state);
        }
        drop(state);
        if let Some(loop_handle) = loop_handle {
            tracing::info!(
                target: "codeagent_observability",
                "request abort forwarding to loop handle"
            );
            loop_handle.abort();
        } else {
            tracing::info!(
                target: "codeagent_observability",
                "request abort has no loop handle"
            );
        }
        Ok(AbortReceipt {
            instance_id,
            run_id,
            disposition,
        })
    }
    /// 关闭受理门禁。立即关闭需结算队列并取消当前 Run，平滑关闭由 worker 排空。
    pub fn begin_shutdown(&self, mode: ShutdownMode) {
        let mut state = self.state.lock().unwrap();
        if state.lifecycle == InstanceLifecycle::Closed {
            return;
        }
        state.lifecycle = InstanceLifecycle::Closing;
        let loop_handle = if mode == ShutdownMode::AbortActive {
            self.settle_pending_inputs(&mut state, NotProcessedReason::Closing);
            state
                .active_run
                .as_mut()
                .filter(|run| !run.cancellation_token.is_cancelled())
                .and_then(|run| {
                    // 与 request_abort 一致：真实 Loop 在运行时先把观测状态登记为中断中。
                    if run.stage == RunStage::Running {
                        run.observed_loop_status = Some(LoopStatus::Interrupting);
                    }
                    run.interrupt()
                })
        } else {
            None
        };
        self.publish_snapshot(&mut state);
        self.worker_wakeup.notify_one();
        drop(state);
        if let Some(loop_handle) = loop_handle {
            loop_handle.abort();
        }
    }
    /// 在目录锁保护下关闭空闲持久代次，唤醒 worker 使其退出。
    pub fn retire_idle_generation(&self) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.lifecycle != InstanceLifecycle::Active
            || state.fault.is_some()
            || state.active_run.is_some()
            || !state.pending_inputs.is_empty()
        {
            return false;
        }
        state.lifecycle = InstanceLifecycle::Closed;
        self.publish_snapshot(&mut state);
        self.worker_wakeup.notify_one();
        true
    }
    /// 等待同一个 worker 退出；超时保留任务句柄，便于后续重试。
    pub async fn join_worker(&self) -> Result<(), AgentError> {
        timeout(self.runtime_config.drain_timeout, async {
            let mut worker_task = self.worker_task.lock().await;
            if let Some(worker) = worker_task.as_mut() {
                worker.await.map_err(|_| AgentError::WorkerFaulted)?;
                worker_task.take();
            }
            let mut state = self.state.lock().unwrap();
            if state.lifecycle != InstanceLifecycle::Closed {
                state.lifecycle = InstanceLifecycle::Closed;
                self.publish_snapshot(&mut state);
            }
            Ok(())
        })
        .await
        .map_err(|_| AgentError::CleanupTimeout)?
    }
}
impl<H> InstanceState<H> {
    fn ensure_accepting(&self) -> Result<(), AgentError> {
        match self.lifecycle {
            InstanceLifecycle::Closed => Err(AgentError::Disposed),
            InstanceLifecycle::Closing => Err(AgentError::Closing),
            InstanceLifecycle::Active if self.fault.is_some() => Err(AgentError::InstanceFaulted),
            InstanceLifecycle::Active => Ok(()),
        }
    }
}
impl<H> ActiveRun<H> {
    fn interrupt(&mut self) -> Option<Arc<H>> {
        self.cancellation_token.cancel();
        self.loop_handle.clone()
    }
}
impl<H: LoopHandle> Drop for AgentInstance<H> {
    fn drop(&mut self) {
        self.worker_wakeup.notify_one()
    }
}
