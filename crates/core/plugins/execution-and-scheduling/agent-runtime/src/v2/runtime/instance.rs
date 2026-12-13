//! 实例锁同时保护活动 Run、输入队列和结果索引，业务执行和 join_worker 在锁外进行。

use super::*;
use crate::v2::input_origin::{INPUT_KIND_META_KEY, INPUT_PLUGIN_META_KEY};
use crate::v2::queue::{
    AcceptedInput, QueueKind, events as queue_events, followup::FollowupQueue,
    merge_in_acceptance_order, now_ms, steering::queue::SteerQueue,
};
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    RunContinuation, RunContinuationInput, RunContinuationWaterfall,
};
use cordis_plugin_sdk::Event as _;
use std::{
    collections::{HashMap, VecDeque},
    sync::Weak,
};
use tokio::{
    sync::{Mutex as AsyncMutex, Notify},
    task::JoinHandle,
    time::Instant,
};

#[cfg(test)]
#[path = "../../../tests/unit/v2/runtime/instance.rs"]
mod tests;

/// 活动 Run 的内部阶段；只用于迁移与取消判定，不直接对外发布。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RunStage {
    Pending,
    Running,
    Finishing,
    /// 终态已交付，正在询问插件是否续推；槽位保持占用。
    Continuing,
}
/// 续推询问的租约：询问期间由 worker 持有，第三段复核时交回。
///
/// 活动 Run 本身留在活动槽位里（阶段为 [`RunStage::Continuing`]），所以询问期间实例保持占用：
/// 对外状态不进入空闲，中止有对象可标记，新到的输入只能入队。租约只携带询问所需的输入，
/// 以及复核时用来确认"槽位里还是这次询问对应的那次 Run"的标识。
pub(super) struct ContinuationLease {
    /// 刚结束、这次询问对应的 Run；复核时它必须仍在活动槽位里。
    pub run_id: RunId,
    /// 交给监听器的输入，是结算时刻的快照。
    pub input: RunContinuationInput,
}
/// 一次续推询问得到的答复：哪次 Run 被询问，监听器的决定是什么。
pub(super) struct ContinuationAnswer {
    /// 被询问的 Run；见 [`ContinuationLease::run_id`]。
    pub run_id: RunId,
    /// 监听器的决定；监听器出错时是不续推。
    pub decision: RunContinuation,
    /// 进入占位时结束 Loop 的那次状态机迁移。Loop 在询问之前就已经结束，结算时不再提交
    /// Loop Finish，只把这次迁移并入本次结算的事件；迁移后的状态换成结算落到的状态。
    pub finish: events::TransitionOutcome,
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
    /// 本 Run 输入的来源：用户提交，还是插件生成；随输入受理时确定，原样交给 Loop。
    pub origin: InputOrigin,
    /// 本 Run 的限额；未设置的项不施加对应上限。
    pub limits: LoopLimits,
    pub principal: Option<core_runtime_services::http_server::RequestPrincipal>,
    /// 本 Run 的输入由 Runtime 自己产生（任务通知）。写入会话时放进 `Message.is_mute`：
    /// 消息照常落盘，但会话服务不广播它的消息事件；用户输入为 `false`。
    pub is_mute: bool,
    pub loop_handle: Option<Arc<H>>,
    pub abort_requested: bool,
    /// 本 Run 的上下文装配消费掉的插队输入；它们的终态跟随本 Run 的报告。
    pub consumed_steers: Vec<SubmissionId>,
    /// 本次 Run 交给 Loop 的 Agent 上下文；Run 结束后的续推询问把它原样交给监听器。
    pub agent_context: Option<Arc<AgentContext>>,
}
/// 同一临界区维护两条队列、活动槽和终态记录，避免提交者观察到半完成的切换。
pub(super) struct InstanceState<H> {
    /// 状态机原始状态；对外 idle/busy 不存储，查询时现算。
    pub agent_state: AgentState,
    pub lifecycle: InstanceLifecycle,
    pub fault: Option<AgentError>,
    pub active_run: Option<ActiveRun<H>>,
    /// 实例当前生效的配置；准入阶段按「非空即刷新」合并后写回这里。
    pub options: AgentOptions,
    /// 排队（followup）输入：当前 Run 结束后按 FIFO 依次作为新的 Run 执行。
    pub followup: FollowupQueue,
    /// 插队（steer）输入：当前 Run 的下一轮上下文装配时一次性出队注入。
    pub steer: SteerQueue,
    pub settled_reports: VecDeque<(Instant, SubmissionReport)>,
    pub report_waiters: HashMap<SubmissionId, watch::Sender<Option<SubmissionReport>>>,
    pub next_submission_seq: u64,
    pub next_run_seq: u64,
}
/// 持有不可变实例上下文、代次上下文、状态订阅和唯一 worker。
pub(super) struct AgentInstance<H: LoopHandle> {
    /// 本次插件代次的 Cordis 上下文；随实例向下游（worker）传递。
    pub(super) ctx: PluginRunContext,
    /// 实例身份：创建后不再变化，事件、报告归属与句柄都读它。
    pub identity: AgentIdentity,
    /// 运行时分配的实例序号，同一会话重建实例时递增。
    pub generation: u64,
    pub session_id: SessionId,
    /// 进程启动方式决定的交互式语义；实例沿用，不随单次输入变化。
    pub interactive: bool,
    pub runtime_config: Arc<RuntimeConfig>,
    /// 与控制器共享的继承索引；受理时登记父链接，构造 Run 上下文时建树。
    pub inheritance: InheritanceIndexHandle,
    pub state: Mutex<InstanceState<H>>,
    /// 状态机持久化状态的订阅通道；快照只在查询时组装，不由通道承载。
    pub state_updates: watch::Sender<AgentState>,
    /// 本地 `permission.asked` 序号：回复时用它判断计数查询期间是否又出现新请求。
    pub(super) permission_wait_epoch: AtomicU64,
    worker_wakeup: Arc<Notify>,
    worker_task: AsyncMutex<Option<JoinHandle<()>>>,
}

/// 构造一代实例所需的装配输入；构造完成后所有权转交实例。
pub(super) struct AgentInstanceAssembly<F: LoopFactory + 'static> {
    /// 本次插件代次的 Cordis 上下文，随实例向下游传递。
    pub ctx: PluginRunContext,
    pub identity: AgentIdentity,
    pub session_id: SessionId,
    pub generation: u64,
    pub agent_options: AgentOptions,
    /// 进程启动方式决定的交互式语义，写入实例上下文与对外快照。
    pub interactive: bool,
    pub runtime_config: Arc<RuntimeConfig>,
    pub loop_factory: Arc<F>,
    /// 与控制器共享的继承索引；实例受理输入时在这里登记父链接。
    pub inheritance: InheritanceIndexHandle,
}

impl<H: LoopHandle + 'static> AgentInstance<H> {
    /// 为新代次构造上下文，用弱引用启动 worker，避免两个对象相互持有。
    pub fn new<F: LoopFactory<Handle = H> + 'static>(
        assembly: AgentInstanceAssembly<F>,
    ) -> Arc<Self> {
        let AgentInstanceAssembly {
            ctx,
            identity,
            session_id,
            generation,
            agent_options,
            interactive,
            runtime_config,
            loop_factory,
            inheritance,
        } = assembly;
        let worker_wakeup = Arc::new(Notify::new());
        // create 事件在实例装配完成后发布；形态先从配置里取出来，随生命周期载荷一起发出。
        let agent_kind = agent_options.agent_kind;
        // 构造即执行 create 动作：先经状态机校验、变更，再发布事件。
        let mut agent_state = state::new_state();
        let created = state::authorize(
            &agent_state,
            state::Action::Agent(state::AgentAction::Create),
            false,
        )
        .expect("a fresh agent state must allow create");
        state::apply(&mut agent_state, created, state::InstanceFacts::default());
        let created_state = agent_state;
        let state_updates = watch::channel(agent_state).0;
        Arc::new_cyclic(|weak: &Weak<Self>| {
            let worker_task = tokio::spawn(worker::run_worker(
                weak.clone(),
                worker_wakeup.clone(),
                loop_factory,
            ));
            let instance = Self {
                ctx,
                identity,
                generation,
                session_id,
                interactive,
                runtime_config,
                inheritance,
                state: Mutex::new(InstanceState {
                    agent_state,
                    lifecycle: InstanceLifecycle::Active,
                    fault: None,
                    active_run: None,
                    options: agent_options,
                    followup: FollowupQueue::default(),
                    steer: SteerQueue::default(),
                    settled_reports: VecDeque::new(),
                    report_waiters: HashMap::new(),
                    next_submission_seq: 0,
                    next_run_seq: 0,
                }),
                state_updates,
                permission_wait_epoch: AtomicU64::new(0),
                worker_wakeup,
                worker_task: AsyncMutex::new(Some(worker_task)),
            };
            // 构造完成即发布 create 事件；此刻还没有订阅者，事件属通知性质。
            events::emit(
                &instance.ctx,
                &instance.identity,
                &[events::RuntimeEvent::Lifecycle {
                    event: created.event,
                    agent_state: created_state,
                    run_id: None,
                    agent_kind,
                }],
            );
            instance
        })
    }
    /// 由当前生效的配置组装一份 `AgentContext`；每个 Run 开始时现拼，配置刷新因此只影响下一个 Run。
    pub fn agent_context(&self, options: &AgentOptions) -> AgentContext {
        AgentContext {
            identity: self.identity.clone(),
            generation: self.generation,
            agent_id: options.agent_id.clone(),
            parent_agent_id: options.parent_agent_id.clone(),
            agent_name: options.agent_name.clone(),
            agent_type: options.agent_type.clone(),
            mode: None,
            // 派发形态：事件消费方据此区分主代理与三种子代理；未声明表示主代理。
            agent_kind: options.agent_kind,
            system_prompt: options.system_prompt.clone(),
            // 空扩展与未声明等价；空来源表示调用方未声明，二者都不占位。
            extras: (!options.extras.is_empty()).then(|| options.extras.clone()),
            // 未指定模型时保持 `None`；Loop 请求阶段据此不提交模型目标，交由模型服务解析。
            model: options.model.clone(),
            // 发起来源与受理时保持一致，供装配与适配阶段识别 compact 等实例。
            source: (!options.source.is_empty()).then(|| options.source.clone()),
            tool_policy: options.tool_policy.clone(),
            interactive: self.interactive,
            // 索引在受理时登记过本代理：自根向下建树，并把本次 Run 的节点标成当前。
            // 未登记（理论上的旧实例/空标识）时保持未知，不合成根节点。
            inheritance_tree: self.inheritance.lock().unwrap().tree_for(&options.agent_id),
        }
    }
    /// 状态机动作：校验通过才变更；返回本次迁移（Agent 事件 + 前后对外状态），
    /// 由调用方在释放状态锁后统一发布。
    ///
    /// 非法动作在 release 下被忽略（正常调度不应触达），debug 下直接断言，
    /// 便于测试暴露绕过状态机的路径。
    pub(super) fn advance(
        &self,
        state: &mut InstanceState<H>,
        action: state::Action,
        has_pending: bool,
    ) -> Option<events::TransitionOutcome> {
        let before = state.agent_state.status;
        match state::authorize(&state.agent_state, action, has_pending) {
            Ok(step) => {
                let facts = state::InstanceFacts {
                    active_run: state.active_run.is_some(),
                };
                state::apply(&mut state.agent_state, step, facts);
                Some(events::TransitionOutcome {
                    event: step.event,
                    before,
                    agent_state: state.agent_state,
                    run_id: state.active_run.as_ref().map(|run| run.run_id.clone()),
                    agent_kind: state.options.agent_kind,
                })
            }
            Err(error) => {
                debug_assert!(false, "illegal agent transition: {error:?}");
                None
            }
        }
    }
    /// 发布一组迁移事件；调用方必须已释放状态锁。
    pub(super) fn publish_transitions(&self, outcomes: &[events::TransitionOutcome]) {
        let mut runtime_events = Vec::new();
        for outcome in outcomes {
            runtime_events.extend(events::project_transition(outcome));
        }
        events::emit(&self.ctx, &self.identity, &runtime_events);
    }
    /// 发布一次 Run 的结算事件；调用方必须已释放状态锁。
    pub(super) fn publish_settlement(&self, settlement: &events::RunSettlement) {
        let runtime_events = events::project_settlement(settlement);
        events::emit(&self.ctx, &self.identity, &runtime_events);
    }
    /// 对外查询包装：身份 + 查询时刻的 `AgentState`。
    ///
    /// 这是 `AgentSnapshot` 的**唯一**组装点：查询时先从 Loop 句柄采样
    /// `loop_status`，再按实例事实刷新派生的 `status`，最后把 `identity` 与
    /// `AgentState` 组装成快照返回。
    ///
    /// 采样在状态锁外进行，避免持有实例锁调用 Loop；写回前比对 Run 代次，
    /// 期间 Run 已切换时丢弃这次采样。
    ///
    /// 写回只发生在采样到了 Loop 状态的时候，也就是活动槽位里的 Run 带着 Loop 句柄时。没有活动
    /// Run，或者 Run 已进入续推占位（[`RunStage::Continuing`]，此时 Loop 已经结束、句柄不再保留）
    /// 时取不到句柄，这两次查询**不发生写回**：状态机里的 `loop_status` 保持上一次迁移留下的值。
    ///
    /// 采样到状态时，运行中和中断中照原样写回；空闲只在一种情况下不写回——采样对应的 Run 仍占用
    /// 活动槽位，且尚未进入续推占位（原因见下面写回处的说明）。
    pub fn snapshot_view(&self) -> AgentSnapshot {
        let (loop_handle, run_id) = {
            let state = self.state.lock().unwrap();
            (
                state
                    .active_run
                    .as_ref()
                    .and_then(|run| run.loop_handle.clone()),
                state.active_run.as_ref().map(|run| run.run_id.clone()),
            )
        };
        // `active_run` 没有 Loop 句柄时（没有活动 Run，或 Run 已进入续推占位）`sample` 为空，
        // 下面整段写回都不执行。
        let sample = loop_handle.map(|loop_handle| (loop_handle.status(), run_id));
        let mut state = self.state.lock().unwrap();
        if let Some((loop_status, sampled_run)) = sample
            && state.active_run.as_ref().map(|run| run.run_id.clone()) == sampled_run
        {
            // 句柄在交出报告之前就报告空闲，而此刻这次 Run 还占着活动槽位、尚未结算：结算
            // （经状态机结束 Loop 或内部收尾）才是把 Loop 状态置为空闲的地方。提前写回会让
            // 结算以为没有运行中的 Loop 可以结束，跳过经状态机的收尾，回到空闲的对外状态
            // 变化事件因此丢失，插件也不再被询问是否续推。
            // 上面的比对已经确认活动槽位里就是采样的那次 Run，这里只看它是否已进入续推占位。
            let sampled_idle_of_active_run = loop_status == LoopStatus::Idle
                && state
                    .active_run
                    .as_ref()
                    .is_some_and(|run| run.stage != RunStage::Continuing);
            if !sampled_idle_of_active_run {
                state.agent_state.loop_status = loop_status;
            }
        }
        let facts = state::InstanceFacts {
            active_run: state.active_run.is_some(),
        };
        state::refresh(&mut state.agent_state, facts);
        AgentSnapshot {
            identity: self.identity.clone(),
            agent_state: state.agent_state,
            interactive: self.interactive,
        }
    }
    /// 订阅状态机持久化的 `AgentState`；没有订阅者时更新直接丢弃。
    pub fn subscribe_state(&self) -> watch::Receiver<AgentState> {
        self.state_updates.subscribe()
    }
    /// 实例当前生效的配置；准入阶段据此派发 waterfall。
    pub fn current_options(&self) -> Result<AgentOptions, AgentError> {
        let state = self.state.lock().unwrap();
        state.ensure_accepting()?;
        Ok(state.options.clone())
    }
    /// 把本次请求声明的配置合并进实例；实例身份不一致时返回 [`AgentError::AgentOptionsConflict`]。
    ///
    /// 合并在状态锁内完成，因此并发的两个准入不会互相覆盖成半合状态；
    /// 合并结果只影响之后的 Run（`LoopInput.agent_context` 在 Run 开始时现拼）。
    pub fn apply_requested_options(&self, requested: &AgentOptions) -> Result<(), AgentError> {
        let mut state = self.state.lock().unwrap();
        state.ensure_accepting()?;
        use core_runtime_services::llm::profiles::PROFILE_IDENTITY;
        if state.active_run.is_some()
            && state.options.extras.get(PROFILE_IDENTITY) != requested.extras.get(PROFILE_IDENTITY)
        {
            return Err(AgentError::AgentOptionsConflict);
        }
        let merged = admission::merge_options(&state.options, requested)?;
        if merged != state.options {
            state.options = merged;
        }
        Ok(())
    }
    /// Returns the lifecycle error that currently prevents accepting input.
    /// `None` means the instance is still active; the caller decides whether a
    /// missing/failed lane is stale.
    pub(super) fn current_admission_error(&self) -> Option<AgentError> {
        self.state.lock().unwrap().ensure_accepting().err()
    }
    /// 受理一条用户输入；`limits` 是调用方为这次 Run 声明的限额，未声明时各项不设上限。
    pub fn accept_input(
        &self,
        prompt: Prompt,
        kind: QueueKind,
        limits: LoopLimits,
    ) -> Result<RunAgentReceipt, AgentError> {
        self.accept(prompt, kind, None, limits, None)
    }

    pub(super) fn accept_bound_input(
        &self,
        prompt: Prompt,
        kind: QueueKind,
        limits: LoopLimits,
        requested: &AgentOptions,
    ) -> Result<RunAgentReceipt, AgentError> {
        self.accept(prompt, kind, None, limits, Some(requested))
    }

    /// 受理一条由 Runtime 自己产生的输入（任务通知）。
    ///
    /// 与用户输入走同一条受理路径与同一组队列，只是写入会话时放进 `Message.is_mute`：模型的
    /// 下一轮请求会看到这段文本，客户端则按旁路消息处理。通知不是调用方发起的 Run，限额取默认值。
    pub fn accept_muted_input(
        &self,
        prompt: Prompt,
        kind: QueueKind,
        notification: SubmissionId,
    ) -> Result<RunAgentReceipt, AgentError> {
        self.accept(
            prompt,
            kind,
            Some(notification),
            LoopLimits::default(),
            None,
        )
    }

    /// 原子分配提交标识，并按调度语义预留活动位置或加入对应队列。
    ///
    /// 实例空闲时两种语义都以新 Run 执行：`Steer` 只有在实例正在运行时才插队，
    /// 否则与排队输入没有区别。两条队列各自受 `max_pending_inputs` 约束。
    fn accept(
        &self,
        prompt: Prompt,
        kind: QueueKind,
        notification: Option<SubmissionId>,
        limits: LoopLimits,
        requested: Option<&AgentOptions>,
    ) -> Result<RunAgentReceipt, AgentError> {
        let mut state = self.state.lock().unwrap();
        state.ensure_accepting()?;
        // Preparation can yield after admission. Recheck the binding in the queue lock.
        use core_runtime_services::llm::profiles::PROFILE_IDENTITY;
        if let Some(options) = requested
            && options.extras.get(PROFILE_IDENTITY) != state.options.extras.get(PROFILE_IDENTITY)
        {
            return Err(AgentError::AgentOptionsConflict);
        }
        let principal = core_runtime_services::llm::model_route_principal();
        let queued = match kind {
            QueueKind::Steer => state.steer.len(),
            QueueKind::Followup => state.followup.len(),
        };
        if state.active_run.is_some() && queued >= self.runtime_config.max_pending_inputs {
            return Err(AgentError::QueueFull);
        }
        // 在唤醒 worker 之前登记父链接：worker 组装 Run 上下文时就能读到本次受理。
        // 准入合并保证同一实例的父链接不会被后续输入改写；这里登记的是当前生效配置。
        self.inheritance.lock().unwrap().record(
            state.options.agent_id.clone(),
            state.options.parent_agent_id.clone(),
            state.options.agent_name.clone(),
        );
        state.next_submission_seq += 1;
        let instance_id = self.identity.agent_instance_id.clone();
        let claim = core_runtime_services::recovery::current_claim();
        let submission_id = claim
            .as_ref()
            .map(|k| k.submission_id.clone())
            .or(notification)
            .unwrap_or_else(|| {
                SubmissionId::new(format!("{instance_id}-s{}", state.next_submission_seq))
            });
        let is_mute = core_runtime_services::recovery::is_notification(&submission_id.to_string());
        if is_mute
            && (state.active_run.as_ref().is_some_and(|run| {
                run.submission_id == submission_id || run.consumed_steers.contains(&submission_id)
            }) || state
                .steer
                .iter()
                .chain(state.followup.iter())
                .any(|input| input.submission_id == submission_id)
                || state
                    .settled_reports
                    .iter()
                    .any(|(_, report)| report.submission_id == submission_id))
        {
            return Err(AgentError::CancelledBeforeStart);
        }
        recovery::admit(
            &self.ctx,
            RunAgentRequest {
                session_id: self.session_id.clone(),
                prompt: prompt.clone(),
                agent_options: state.options.clone(),
                steer: Some(kind == QueueKind::Steer),
                limits: limits.clone(),
            },
            &submission_id,
            is_mute,
            claim.as_ref(),
        )?;
        let input = AcceptedInput {
            submission_id: submission_id.clone(),
            kind,
            sequence: state.next_submission_seq,
            is_mute,
            prompt,
            // 经 run_agent 提交的输入和 Runtime 自己产生的任务通知都按用户来源受理；
            // 只有续推产生的输入是系统来源。
            origin: InputOrigin::User,
            limits,
            principal,
            queued_at_ms: now_ms(),
        };
        let idle = state.active_run.is_none();
        let disposition = if idle {
            RunDisposition::Started {
                run_id: self.begin_run(&mut state, input),
            }
        } else {
            RunDisposition::Queued {
                position: match kind {
                    QueueKind::Steer => state.steer.push(input),
                    QueueKind::Followup => state.followup.push(input),
                },
            }
        };
        // 入队事件只描述用户可见的排队区：Runtime 自己的任务通知不进快照。
        let mut queue_events = Vec::new();
        if matches!(&disposition, RunDisposition::Queued { .. }) && !is_mute {
            queue_events.push(queue_events::QueueEvent::Snapshot(queue_events::snapshot(
                &self.session_id.to_string(),
                state.followup.iter().chain(state.steer.iter()),
            )));
        }
        let position = match &disposition {
            RunDisposition::Started { .. } => None,
            RunDisposition::Queued { position } => Some(*position),
        };
        // 受理事实是判断插队是否生效的唯一事实源：这条输入进了哪条队列、实例当时是否空闲。
        tracing::debug!(
            target: crate::LOG_TARGET,
            session_id = %self.session_id,
            submission_id = %submission_id,
            queue = ?kind,
            idle,
            position,
            steer_pending = state.steer.len(),
            followup_pending = state.followup.len(),
            "input_admitted"
        );
        let change = self.publish_state(&mut state);
        self.worker_wakeup.notify_one();
        drop(state);
        queue_events::emit(&self.ctx, &queue_events);
        if let Some(change) = change {
            events::emit(
                &self.ctx,
                &self.identity,
                &events::project_status_change(&change),
            );
        }
        Ok(RunAgentReceipt {
            submission_id,
            instance_id,
            disposition,
        })
    }
    /// 一次性取出全部插队输入，返回顺序为受理顺序。
    ///
    /// 上下文装配阶段调用：这些输入不再属于任何队列，由调用方注入当前 Run。取走的
    /// 可见输入作为出队事实发布；`is_mute` 的任务通知不对外可见。
    pub fn take_steer_inputs(&self) -> Vec<AcceptedInput> {
        let taken = {
            let mut state = self.state.lock().unwrap();
            let Some(run) = state.active_run.as_ref() else {
                return Vec::new();
            };
            // Cross-principal inputs keep priority but must start with their own
            // authority. Never attach them to a more privileged execution.
            let count = state
                .steer
                .iter()
                .take_while(|input| input.principal == run.principal)
                .count();
            {
                for input in state.steer.iter().take(count) {
                    if recovery::checkpoint(
                        &self.ctx,
                        &self.session_id,
                        &input.submission_id,
                        Some(&run.run_id),
                        RecoveryPhase::Consumed,
                    )
                    .is_err()
                    {
                        run.cancellation_token.cancel();
                        return Vec::new();
                    }
                }
            }
            state.take_steer_inputs(count)
        };
        let consumed = queue_events::consumed(&self.session_id.to_string(), taken.iter());
        if !consumed.items.is_empty() {
            queue_events::emit(&self.ctx, &[queue_events::QueueEvent::Consumed(consumed)]);
        }
        taken
    }
    /// 输入占用活动位置时才分配新的 RunId 和独立的取消令牌。
    pub fn begin_run(&self, state: &mut InstanceState<H>, input: AcceptedInput) -> RunId {
        state.next_run_seq += 1;
        let run_id = RunId::new(format!(
            "{}-r{}",
            self.identity.agent_instance_id, state.next_run_seq
        ));
        state.active_run = Some(ActiveRun {
            run_id: run_id.clone(),
            submission_id: input.submission_id,
            stage: RunStage::Pending,
            cancellation_token: CancellationToken::new(),
            pending_prompt: Some(input.prompt),
            origin: input.origin,
            limits: input.limits,
            principal: input.principal,
            is_mute: input.is_mute,
            loop_handle: None,
            abort_requested: false,
            consumed_steers: Vec::new(),
            agent_context: None,
        });
        run_id
    }
    /// 结算第一段的末尾：判断这次 Run 结束后是否询问插件续推；询问则进入占位并签发租约。
    ///
    /// 以下条件全部成立才询问（设计 3.3 节）：
    ///
    /// - 本代次登记了续推询问的监听器。没有监听器时不占位，结算流程与以前完全相同。
    /// - 实例没有故障，且生命周期仍在进行中。
    /// - 本次 Run 得到了 Loop 的报告。Loop 创建失败或 worker 出错时没有可交给插件的结果。
    /// - 排队与插队两条队列都是空的。有排队输入时排队输入优先，不续推。
    /// - 状态机允许现在结束这次 Run 的 Loop。这条直接采用状态机对 Loop Finish 的判定：Agent 处于
    ///   运行中、中止中或关闭中，并且 Loop 处于运行中或中断中。不满足时不询问续推，由原有的结算
    ///   路径收尾。不满足的情形是 Agent 在等待用户回复（权限请求还没有回复）：这时询问插件是否
    ///   续推并不合适，占位也会改变用户回复时所要求的等待状态；Loop 可能在这种等待期间返回，
    ///   例如审批超时后被拒绝。
    ///   真实的句柄在交出报告之前就回到空闲，但它仍占着活动槽位时查询不会把这个空闲写回状态机
    ///   （见 [`Self::snapshot_view`]），所以 Loop 已经交出报告的 Run 仍满足这一条。
    ///
    ///   被用户中断的 Run 仍然要询问：Agent 此时处于中止中，在允许的范围里，询问里的中止标记
    ///   是插件得知用户按了中断的途径。
    ///
    /// 调用方必须持有状态锁，并且刚结束的 Run 仍在活动槽位里。成立时把它留在槽位里、
    /// 阶段改为 [`RunStage::Continuing`]（占位），并经状态机结束它的 Loop；不成立时不改动任何状态，
    /// 由调用方清空槽位。返回的迁移是这次 Loop 结束，调用方随这次 Run 的结算一起发布。
    pub(super) fn take_continuation_lease(
        &self,
        state: &mut InstanceState<H>,
        executed: Option<&RunReport>,
    ) -> Option<(ContinuationLease, events::TransitionOutcome)> {
        let report = executed?;
        let active_run = state.active_run.as_ref()?;
        // 占位开始时要经状态机结束 Loop，所以先问状态机现在是否允许：它与下面的提交是同一个判定，
        // 不会出现这里放行而提交被拒绝的情况。
        let can_finish_loop = state::authorize(
            &state.agent_state,
            state::Action::Loop(state::LoopAction::Finish),
            /* has_pending */ true,
        )
        .is_ok();
        if state.fault.is_some()
            || state.lifecycle != InstanceLifecycle::Active
            || !can_finish_loop
            || !state.followup.is_empty()
            || state.steer.len() != 0
            || !self.has_continuation_listener()
        {
            return None;
        }
        let lease = ContinuationLease {
            run_id: active_run.run_id.clone(),
            input: RunContinuationInput {
                session_id: self.session_id.clone(),
                run_id: active_run.run_id.clone(),
                agent_context: active_run.agent_context.clone()?,
                report: report.clone(),
                abort_requested: active_run.abort_requested,
                // 走到这里两条队列都是空的。
                queued_inputs: 0,
                first_message_id: report.first_message_id.clone(),
                input_origin: active_run.origin.clone(),
                cancellation: active_run.cancellation_token.clone(),
            },
        };
        let active_run = state
            .active_run
            .as_mut()
            .expect("the active run was just read");
        // Loop 已经返回：占位期间没有可以中断的对象，放开句柄，也不再采样它的状态。
        active_run.loop_handle = None;
        active_run.stage = RunStage::Continuing;
        // Loop 结束要在这里经状态机登记，不能等到询问返回：询问期间不持锁，查询和状态订阅
        // 读到的 Loop 状态必须是空闲。队列按"还有待执行的工作"看待，Agent 因此保持运行态。
        // Loop 结束本身没有事件，对外状态前后都是忙，所以这一步不发布任何事件。
        // 进入占位前已经用同一个判定校验过，期间状态没有变化，所以这次提交不会被拒绝。
        let finish = self
            .advance(
                state,
                state::Action::Loop(state::LoopAction::Finish),
                /* has_pending */ true,
            )
            .expect("the placeholder was entered only after this transition was authorized");
        // 把新的状态交给订阅者。对外状态前后都是忙，所以没有对外状态变化要发布。
        debug_assert!(self.publish_state(state).is_none());
        Some((lease, finish))
    }
    /// 本代次是否登记了续推询问的监听器。
    ///
    /// 只读事件目录，不认领回调；没有监听器时结算不多出任何异步调度。
    fn has_continuation_listener(&self) -> bool {
        self.ctx
            .context()
            .event_listeners()
            .iter()
            .any(|listener| listener.event_name() == RunContinuationWaterfall::NAME)
    }
    /// 结算第二段：不持锁发布续推询问。监听器出错或没有给出决定时按不续推处理，
    /// 不给实例留下故障：这是插件一侧的问题，不影响实例继续执行输入。
    ///
    /// `finish` 是进入占位时结束 Loop 的那次迁移，随答复交回，由结算一并发布。
    pub(super) async fn ask_continuation(
        &self,
        lease: ContinuationLease,
        finish: events::TransitionOutcome,
    ) -> ContinuationAnswer {
        let decision = self
            .ctx
            .waterfall::<RunContinuationWaterfall, _, _>(lease.input, |_| async {
                Ok(RunContinuation::Stop)
            })
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(
                    target: crate::LOG_TARGET,
                    session_id = %self.session_id,
                    error.type = continuation_inquiry_error_type(&error),
                    "run_continuation_inquiry_failed"
                );
                RunContinuation::Stop
            });
        ContinuationAnswer {
            run_id: lease.run_id,
            decision,
            finish,
        }
    }
    /// 结算第三段：复核续推。五项检查全部通过时以监听器给出的输入启动新的 Run 并返回 `true`
    /// （新 Run 取代活动槽位里占位的旧 Run）；任一项不满足就放弃续推并返回 `false`，
    /// 活动槽位保持原样，由调用方清空。
    ///
    /// 检查顺序见设计 3.5 节：中止标记与取消令牌、生命周期、故障、两条队列、决定本身。
    /// 调用方必须持有状态锁。
    pub(super) fn resolve_continuation(
        &self,
        state: &mut InstanceState<H>,
        answer: &ContinuationAnswer,
    ) -> bool {
        let active_run = state
            .active_run
            .as_mut()
            .filter(|run| run.run_id == answer.run_id);
        let Some(active_run) = active_run else {
            return false;
        };
        let (prompt, meta, limits) = match &answer.decision {
            RunContinuation::Continue {
                prompt,
                meta,
                limits,
            } => (prompt.clone(), meta, limits.clone()),
            RunContinuation::Stop => return false,
        };
        if active_run.abort_requested
            || active_run.cancellation_token.is_cancelled()
            || state.lifecycle != InstanceLifecycle::Active
            || state.fault.is_some()
            || !state.followup.is_empty()
            || state.steer.len() != 0
        {
            return false;
        }
        // 续推产生的输入不是调用方提交的：按系统来源受理，提交标识与用户输入共用同一个序号。
        state.next_submission_seq += 1;
        let submission_id = SubmissionId::new(format!(
            "{}-s{}",
            self.identity.agent_instance_id, state.next_submission_seq
        ));
        self.begin_run(
            state,
            AcceptedInput {
                submission_id,
                kind: QueueKind::Followup,
                sequence: state.next_submission_seq,
                is_mute: false,
                prompt,
                origin: continuation_origin(&meta),
                limits,
                principal: None,
                queued_at_ms: now_ms(),
            },
        );
        true
    }
    /// 在状态锁内刷新派生状态并发布 `AgentState`。
    ///
    /// 通道只承载状态机的持久化状态；`AgentSnapshot` 只在查询时由
    /// [`Self::snapshot_view`] 组装。生命周期、故障和中止受理都不再单独成态：
    /// 故障通过错误码表达，关闭通过实例注册表的存在性表达。
    pub fn publish_state(&self, state: &mut InstanceState<H>) -> Option<events::StatusChange> {
        let before = state.agent_state.status;
        let facts = state::InstanceFacts {
            active_run: state.active_run.is_some(),
        };
        // 输入受理等路径会改变实例事实但不经过状态机，发布前先刷新派生的 status。
        state::refresh(&mut state.agent_state, facts);
        self.state_updates.send_replace(state.agent_state);
        (before != state.agent_state.status).then_some(events::StatusChange {
            before,
            after: state.agent_state.status,
        })
    }
    /// `permission.asked`：记录一次等待中的权限请求，运行中的实例切到 `Pending`。
    ///
    /// 计数按会话聚合，同一会话可能连续收到多条 ask：只有第一条需要状态迁移，
    /// 后续只推进本地序号，供回复时判断计数查询期间是否又出现了新请求。
    /// 返回本次是否真的发生了 `Running → Pending`。
    pub(super) fn note_permission_asked(&self) -> bool {
        let mut state = self.state.lock().unwrap();
        self.permission_wait_epoch.fetch_add(1, Ordering::SeqCst);
        if state.agent_state.agent_status != AgentStatus::Running {
            return false;
        }
        let outcome = self.advance(
            &mut state,
            state::Action::Agent(state::AgentAction::Ask),
            false,
        );
        let change = self.publish_state(&mut state);
        drop(state);
        self.publish_wait_transition(outcome, change);
        true
    }
    /// 当前等待序号；回复处理在计数查询前读取，查询后交给
    /// [`Self::finish_permission_wait`] 复核。
    pub(super) fn permission_wait_epoch(&self) -> u64 {
        self.permission_wait_epoch.load(Ordering::SeqCst)
    }
    /// 当前是否正在等待用户回复权限请求。
    pub(super) fn is_awaiting_permission(&self) -> bool {
        self.state.lock().unwrap().agent_state.agent_status == AgentStatus::Pending
    }
    /// `permission.replied` 且会话待审批计数归零：`Pending → Running`。
    ///
    /// 计数查询与状态迁移之间可能又有新的 ask：序号不一致时保持等待，由新的
    /// ask 继续维持 `Pending`。返回本次是否真的恢复了运行。
    pub(super) fn finish_permission_wait(&self, observed_epoch: u64) -> bool {
        let mut state = self.state.lock().unwrap();
        if self.permission_wait_epoch.load(Ordering::SeqCst) != observed_epoch
            || state.agent_state.agent_status != AgentStatus::Pending
        {
            return false;
        }
        let outcome = self.advance(
            &mut state,
            state::Action::Agent(state::AgentAction::Reply),
            false,
        );
        let change = self.publish_state(&mut state);
        drop(state);
        self.publish_wait_transition(outcome, change);
        true
    }
    /// 在锁外发布权限等待的迁移及其派生的对外状态变化。
    fn publish_wait_transition(
        &self,
        outcome: Option<events::TransitionOutcome>,
        change: Option<events::StatusChange>,
    ) {
        if let Some(outcome) = &outcome {
            self.publish_transitions(std::slice::from_ref(outcome));
        }
        if let Some(change) = change {
            events::emit(
                &self.ctx,
                &self.identity,
                &events::project_status_change(&change),
            );
        }
    }
    /// 等待空闲时的结算事实：关闭与故障提前报错，活动 Run 表示尚未空闲。
    pub fn idle_state(&self) -> Result<bool, AgentError> {
        let state = self.state.lock().unwrap();
        match state.lifecycle {
            InstanceLifecycle::Closed => Err(AgentError::Disposed),
            InstanceLifecycle::Closing => Err(AgentError::Closing),
            InstanceLifecycle::Active if state.fault.is_some() => Err(AgentError::InstanceFaulted),
            InstanceLifecycle::Active if state.active_run.is_some() => Ok(false),
            InstanceLifecycle::Active => Ok(true),
        }
    }
    /// 返回查询时刻的快照：从 Loop 句柄采样 `loop_status`、刷新派生的 `status`
    /// 后组装 `AgentSnapshot`。
    pub fn snapshot(&self) -> AgentSnapshot {
        self.snapshot_view()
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
    /// 逐项结算尚未分配 RunId 的输入（插队与排队），唤醒相应等待者。
    ///
    /// 两条队列都按受理顺序结算，每条输入各自得到一个终态。返回这次清空是否移除了
    /// 对外可见的输入：调用方据此在锁外补一条空快照，客户端不会再把它们当成待执行。
    pub fn settle_pending_inputs(
        &self,
        state: &mut InstanceState<H>,
        reason: NotProcessedReason,
    ) -> bool {
        let inputs = merge_in_acceptance_order(state.followup.take_all(), state.steer.take_all());
        let purged_visible = inputs.iter().any(|input| !input.is_mute);
        for input in inputs {
            if recovery::checkpoint(
                &self.ctx,
                &self.session_id,
                &input.submission_id,
                None,
                RecoveryPhase::Cancelled,
            )
            .is_err()
            {
                tracing::warn!("queued cancellation checkpoint failed");
            }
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
        purged_visible
    }
    /// 锁内确认目标并标记请求，再在锁外调用 Loop 的取消入口。
    pub fn request_abort(&self, expected: Option<&RunId>) -> Result<AbortReceipt, AgentError> {
        let mut state = self.state.lock().unwrap();
        match state.lifecycle {
            InstanceLifecycle::Closed => return Err(AgentError::Disposed),
            InstanceLifecycle::Closing => return Err(AgentError::Closing),
            InstanceLifecycle::Active => {}
        }
        let instance_id = self.identity.agent_instance_id.clone();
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
                // 续推询问期间（占位）的中止只标记与取消令牌，不交给状态机：
                // 此时 Loop 已经结束，提交 Abort 会让 Agent 停在没有 Loop 可以收尾的状态。
                let in_continuation = run.stage == RunStage::Continuing;
                let loop_handle = match run.stage {
                    RunStage::Pending => {
                        run.cancellation_token.cancel();
                        None
                    }
                    RunStage::Running => run.interrupt(),
                    RunStage::Continuing => {
                        run.cancellation_token.cancel();
                        None
                    }
                    // 收尾阶段 Loop 已经返回：没有可以中断的对象。
                    RunStage::Finishing => None,
                };
                if in_continuation {
                    drop(state);
                    return Ok(AbortReceipt {
                        instance_id,
                        run_id,
                        disposition: AbortDisposition::Accepted,
                    });
                }
                (AbortDisposition::Accepted, loop_handle)
            }
        };
        let mut outcomes = Vec::new();
        let mut change = None;
        if disposition == AbortDisposition::Accepted {
            if matches!(
                state.agent_state.agent_status,
                AgentStatus::Creating | AgentStatus::Running | AgentStatus::Pending
            ) {
                outcomes.extend(self.advance(
                    &mut state,
                    state::Action::Agent(state::AgentAction::Abort),
                    false,
                ));
            }
            if loop_handle.is_some() && state.agent_state.loop_status == LoopStatus::Running {
                outcomes.extend(self.advance(
                    &mut state,
                    state::Action::Loop(state::LoopAction::Abort),
                    false,
                ));
            }
            change = self.publish_state(&mut state);
        }
        drop(state);
        self.publish_transitions(&outcomes);
        if let Some(change) = change {
            events::emit(
                &self.ctx,
                &self.identity,
                &events::project_status_change(&change),
            );
        }
        if let Some(loop_handle) = loop_handle {
            loop_handle.abort();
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
        let mut purged = false;
        let loop_handle = if mode == ShutdownMode::AbortActive {
            purged = self.settle_pending_inputs(&mut state, NotProcessedReason::Closing);
            state
                .active_run
                .as_mut()
                .filter(|run| !run.cancellation_token.is_cancelled())
                .and_then(|run| run.interrupt())
        } else {
            None
        };
        // 重复 shutdown 时实例已在 Disposing/Disposed，Dispose 动作按非法路径跳过。
        let mut outcomes = Vec::new();
        if !matches!(
            state.agent_state.agent_status,
            AgentStatus::Disposing | AgentStatus::Disposed
        ) {
            outcomes.extend(self.advance(
                &mut state,
                state::Action::Agent(state::AgentAction::Dispose),
                false,
            ));
        }
        if loop_handle.is_some() && state.agent_state.loop_status == LoopStatus::Running {
            outcomes.extend(self.advance(
                &mut state,
                state::Action::Loop(state::LoopAction::Abort),
                false,
            ));
        }
        let change = self.publish_state(&mut state);
        self.worker_wakeup.notify_one();
        drop(state);
        if purged {
            queue_events::emit(
                &self.ctx,
                &[queue_events::QueueEvent::Snapshot(
                    queue_events::empty_snapshot(&self.session_id.to_string()),
                )],
            );
        }
        self.publish_transitions(&outcomes);
        if let Some(change) = change {
            events::emit(
                &self.ctx,
                &self.identity,
                &events::project_status_change(&change),
            );
        }
        if let Some(loop_handle) = loop_handle {
            loop_handle.abort();
        }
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
            let mut outcomes = Vec::new();
            let mut change = None;
            if state.lifecycle != InstanceLifecycle::Closed {
                state.lifecycle = InstanceLifecycle::Closed;
                let before = state.agent_state.status;
                let facts = state::InstanceFacts {
                    active_run: state.active_run.is_some(),
                };
                if let Some(event) = state::complete_dispose(&mut state.agent_state, facts) {
                    outcomes.push(events::TransitionOutcome {
                        event,
                        before,
                        agent_state: state.agent_state,
                        run_id: state.active_run.as_ref().map(|run| run.run_id.clone()),
                        agent_kind: state.options.agent_kind,
                    });
                }
                change = self.publish_state(&mut state);
            }
            drop(state);
            self.publish_transitions(&outcomes);
            if let Some(change) = change {
                events::emit(
                    &self.ctx,
                    &self.identity,
                    &events::project_status_change(&change),
                );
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
    /// 一次性取出全部插队输入，返回顺序为受理顺序。
    ///
    /// 上下文装配阶段由插队监听器调用：这些输入不再属于任何队列，由监听器转成附件
    /// 注入当前 Run。被消费的输入登记到活动 Run 上，终态随这次 Run 的报告一起交付。
    pub(super) fn take_steer_inputs(&mut self, count: usize) -> Vec<AcceptedInput> {
        let taken = self.steer.take_prefix(count);
        if let Some(run) = self.active_run.as_mut() {
            run.consumed_steers
                .extend(taken.iter().map(|input| input.submission_id.clone()));
        }
        taken
    }
    /// 把插队队列的第一条转入排队队列，由它负责触发下一次 Run。
    ///
    /// Run 结束后仍留在插队队列里的输入没有 Run 可以注入：第一条转入排队队列，
    /// 其余留在插队队列，由下一次 Run 的上下文装配阶段注入。
    pub(super) fn promote_first_steer(&mut self) {
        if let Some(input) = self.steer.take_first() {
            self.followup.promote(input);
        }
    }
}
impl<H> ActiveRun<H> {
    fn interrupt(&mut self) -> Option<Arc<H>> {
        self.cancellation_token.cancel();
        self.loop_handle.clone()
    }
}
/// 续推产生的输入的来源：`System`，插件与类别取自决定里 `meta` 的两个键，缺少时为空串。
///
/// `inputPlugin` / `inputKind` 两个键由续推监听器负责提供，Runtime 不替它补默认值：决定没有
/// 给出这两个键（或给出的不是字符串）时，对应的标记为空串。即使两个键都缺少，输入仍按系统
/// 来源受理：它由监听器产生，不是用户提交的输入。
fn continuation_origin(
    meta: &std::collections::BTreeMap<String, serde_json::Value>,
) -> InputOrigin {
    let text = |key: &str| {
        meta.get(key)
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    InputOrigin::System {
        plugin: text(INPUT_PLUGIN_META_KEY),
        kind: text(INPUT_KIND_META_KEY),
    }
}
/// 续推询问失败时写进日志的错误类别（`error.type`）。
///
/// 只给出稳定的类别，不带错误的原文：监听器返回的错误是插件自己写的文字，可能含有不能
/// 写进日志的内容。Cordis 把回调的 panic 也转成一种回调错误，与监听器自己返回的错误落在
/// 同一个变体里，只有错误文字不同；这里拿错误文字与 Cordis 的固定文字比较，比较的结果
/// （是否 panic）才是写进日志的类别，错误文字本身不写进日志。
fn continuation_inquiry_error_type(error: &cordis_plugin_sdk::DispatchError) -> &'static str {
    use cordis_plugin_sdk::DispatchError;
    /// Cordis 把回调的 panic 转成错误时使用的固定文字。
    const CALLBACK_PANICKED: &str = "event callback panicked";
    let callback = |errors: &[cordis_plugin_sdk::CallbackFailure]| {
        if errors
            .iter()
            .any(|failure| failure.error.to_string() == CALLBACK_PANICKED)
        {
            "listener_panicked"
        } else {
            "listener_failed"
        }
    };
    let terminal = |error: &cordis_plugin_sdk::CallbackError| {
        if error.to_string() == CALLBACK_PANICKED {
            "listener_panicked"
        } else {
            "listener_failed"
        }
    };
    match error {
        DispatchError::Callbacks(failures) => callback(failures),
        DispatchError::Terminal(error) => terminal(error),
        DispatchError::WrongMode { .. } => "wrong_mode",
        DispatchError::UnsupportedListener { .. } => "unsupported_listener",
        DispatchError::Check { .. } => "dispatch_check_failed",
        DispatchError::InvalidEventName => "invalid_event_name",
        DispatchError::ForeignRuntime => "foreign_runtime",
        DispatchError::EventTypeConflict(_) => "event_type_conflict",
        DispatchError::SequenceExhausted => "sequence_exhausted",
    }
}
impl<H: LoopHandle> Drop for AgentInstance<H> {
    fn drop(&mut self) {
        self.worker_wakeup.notify_one()
    }
}
