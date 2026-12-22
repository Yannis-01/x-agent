//! 每个会话独立提交变更，声明发送权后在锁外排空通知。
use crate::{events::Notice, queue::Work};
use core_contracts::{CancellationToken, SessionId};
use session_state_contracts::*;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

/// 首项释放后依然有效的 Run 领取条件，回到 Idle 时一并清除。
pub(crate) struct ActiveRun {
    /// 首条输入的认证主体。
    pub principal: PrincipalKey,
    /// 首条输入冻结的配置兼容键。
    pub key: CompatibilityKey,
    /// 本次 Run 的中断信号。
    pub cancel: CancellationToken,
}

#[derive(Default)]
pub(crate) struct Slot {
    /// 会话当前运行状态。
    pub status: SessionStatus,
    /// 从 StartPrompt 到回到 Idle 期间有效；单条输入的释放不结束 Run。
    pub active_run: Option<ActiveRun>,
    /// 按受理顺序存放输入和命令。
    pub works: VecDeque<Work>,
    /// 仅在本分区内有效的签发权。
    pub issuer: TokenIssuer,
    /// 最近一次领取代次。
    pub generation: u64,
    /// 仅向受信调度方公开的版本。
    pub revision: u64,
    /// 各调用主体独立的公开版本。
    pub public_revisions: HashMap<String, u64>,
    /// 本次提交已确认的公开输入。
    pub confirmed: Vec<QueuedInput>,
    /// 已提交、等待投递的事实。
    pub outbox: VecDeque<Notice>,
    /// 是否已有发送者负责排空。
    publishing: bool,
    /// 会话关闭后拒绝领取，显式恢复时再开放。
    pub closing: bool,
    /// 关闭代次，防止迟到的持久登记跨越重开。
    pub epoch: u64,
    /// 命令正在写入恢复日志。
    pub registering: bool,
    /// 命令正在退出，持久标记清除前不放行后继。
    pub finishing: bool,
    /// 未能核实恢复状态，隔离该会话。
    pub faulted: bool,
}

impl Slot {
    /// 仅在会话可用时允许新受理和领取。
    pub fn ensure_open(&self) -> StateResult<()> {
        if self.faulted {
            return Err(StateError::Unavailable);
        }
        if self.closing {
            return Err(StateError::Closing);
        }
        Ok(())
    }

    /// 状态比较和迁移在同一分区内完成。
    fn transition_locked(&mut self, from: SessionStatus, to: SessionStatus) -> StateResult<()> {
        use SessionStatus::*;
        let legal = match (from, to) {
            (Busy, RequiresAction) | (RequiresAction, Busy) => true,
            (Busy | RequiresAction, Idle) => {
                !self.works.iter().any(|w| w.status == WorkStatus::Running)
            }
            _ => false,
        };
        if from != self.status || !legal {
            return Err(StateError::InvalidTransition);
        }
        if to == Idle {
            self.active_run = None;
        }
        self.status = to;
        Ok(())
    }
}

#[derive(Clone)]
pub(crate) struct Store {
    /// 分区目录，只在定位会话时短暂持有。
    slots: Arc<Mutex<HashMap<SessionId, Arc<Mutex<Slot>>>>>,
    /// 挂载前从持久日志恢复的隔离名单。
    blocked: Arc<HashSet<SessionId>>,
    /// 插件代次已退出。
    retired: Arc<AtomicBool>,
    /// 本代次命令恢复服务，缺席时仅保证进程内互斥。
    pub recovery: Option<Arc<dyn QueueRecoveryApi>>,
    /// 锁外投递到 Cordis 或测试收集器。
    publish: Arc<dyn Fn(Notice) + Send + Sync>,
    /// 将撤销请求投递给 Runtime，并接收 Waterfall 判定。
    dispatch_work_cancel: Arc<
        dyn Fn(WorkCancelRequest) -> StateFuture<'static, StateResult<WorkCancelDecision>>
            + Send
            + Sync,
    >,
}

impl Store {
    /// 初始化代次，先恢复隔离名单再开放入口。
    pub fn new(
        recovery: Option<Arc<dyn QueueRecoveryApi>>,
        publish: impl Fn(Notice) + Send + Sync + 'static,
    ) -> StateResult<Self> {
        let blocked = recovery
            .as_ref()
            .map(|r| r.blocked_sessions())
            .transpose()?
            .unwrap_or_default();
        Ok(Self {
            slots: Default::default(),
            blocked: Arc::new(blocked.into_iter().collect()),
            retired: Default::default(),
            recovery,
            publish: Arc::new(publish),
            dispatch_work_cancel: Arc::new(default_work_cancel_dispatch),
        })
    }

    /// 替换撤销 Waterfall 的派发器，只在插件装配阶段使用。
    pub fn with_work_cancel_dispatch(
        mut self,
        dispatch: Arc<
            dyn Fn(WorkCancelRequest) -> StateFuture<'static, StateResult<WorkCancelDecision>>
                + Send
                + Sync,
        >,
    ) -> Self {
        self.dispatch_work_cancel = dispatch;
        self
    }

    /// 向当前代次监听者发出撤销 Waterfall；无监听时采用安全默认值。
    async fn dispatch_cancel(&self, request: WorkCancelRequest) -> StateResult<WorkCancelDecision> {
        (self.dispatch_work_cancel)(request).await
    }

    /// 取现有分区；只读访问不为陌生会话分配记录。
    pub fn slot(&self, sid: &SessionId, create: bool) -> StateResult<Option<Arc<Mutex<Slot>>>> {
        if self.blocked.contains(sid) {
            return Err(StateError::Unavailable);
        }
        let mut slots = self.slots.lock().map_err(|_| StateError::Unavailable)?;
        if create && !slots.contains_key(sid) {
            self.require_active()?;
            return Ok(Some(slots.entry(sid.clone()).or_default().clone()));
        }
        Ok(slots.get(sid).cloned())
    }

    /// 退役阻止新增执行，但仍需允许原持有者提交清理事实。
    pub fn require_active(&self) -> StateResult<()> {
        if self.retired.load(Ordering::Acquire) {
            return Err(StateError::Closing);
        }
        Ok(())
    }

    /// 在会话短锁内读状态；读空队列不会创建持久分区。
    pub fn read<T>(
        &self,
        sid: &SessionId,
        f: impl FnOnce(&Slot) -> StateResult<T>,
    ) -> StateResult<T> {
        let Some(slot) = self.slot(sid, false)? else {
            return f(&Slot::default());
        };
        let state = slot.lock().map_err(|_| StateError::Unavailable)?;
        if state.faulted {
            return Err(StateError::Unavailable);
        }
        f(&state)
    }

    /// 统一在锁内提交业务和登记事件，再锁外顺序发送，允许监听者重入。
    pub fn apply_change<T>(
        &self,
        sid: &SessionId,
        change: impl FnOnce(&mut Slot) -> StateResult<T>,
    ) -> StateResult<T> {
        let slot = self.slot(sid, true)?.ok_or(StateError::Unavailable)?;
        let (result, drain) = {
            let mut state = slot.lock().map_err(|_| StateError::Unavailable)?;
            let before = state.projection();
            let result = change(&mut state)?;
            state.plan_events(sid, before);
            let drain = !state.publishing && !state.outbox.is_empty();
            if drain {
                state.publishing = true;
            }
            (result, drain)
        };
        if drain {
            self.publish_in_order(&slot);
        }
        Ok(result)
    }

    /// 每次只在锁内取一项，空队列与让出发送权同步提交。
    fn publish_in_order(&self, slot: &Mutex<Slot>) {
        loop {
            let next = {
                let Ok(mut state) = slot.lock() else {
                    return;
                };
                let Some(next) = state.outbox.pop_front() else {
                    state.publishing = false;
                    return;
                };
                next
            };
            (self.publish)(next);
        }
    }

    /// 退役前关闭各分区，阻止生成新候选。
    pub fn retire(&self) -> StateResult<()> {
        self.retired.store(true, Ordering::Release);
        let sessions: Vec<_> = self
            .slots
            .lock()
            .map_err(|_| StateError::Unavailable)?
            .keys()
            .cloned()
            .collect();
        let mut result = Ok(());
        for sid in sessions {
            if let Err(error) = self.close(&sid) {
                result = Err(error);
            }
        }
        result
    }
}

/// 构造没有外部依赖的进程内队列服务。
pub fn service() -> SessionStateService {
    SessionStateService {
        api: Box::new(Store::new(None, |_| {}).expect("无恢复服务无需加载日志")),
    }
}

/// 无 Runtime 监听时，结算保持幂等成功，未确认资源按未找到处理。
fn default_work_cancel_dispatch(
    request: WorkCancelRequest,
) -> StateFuture<'static, StateResult<WorkCancelDecision>> {
    Box::pin(async move {
        Ok(match request.action {
            WorkCancelAction::SettleRemoved => WorkCancelDecision::Settled,
            WorkCancelAction::CancelUnconfirmed => WorkCancelDecision::NotFound,
        })
    })
}

impl SessionStateApi for Store {
    /// 为已登记会话预留状态分区，重复登记保持幂等。
    fn register_session(&self, sid: &SessionId) -> StateResult<()> {
        self.slot(sid, true)?
            .map(|_| ())
            .ok_or(StateError::Unavailable)
    }

    /// 返回没有进入关闭流程的会话，关闭后的分区会在恢复事件中重新开放。
    fn list_sessions(&self) -> StateResult<Vec<SessionId>> {
        let slots = self.slots.lock().map_err(|_| StateError::Unavailable)?;
        let mut sessions = Vec::with_capacity(slots.len());
        for (sid, slot) in slots.iter() {
            let state = slot.lock().map_err(|_| StateError::Unavailable)?;
            if !state.closing {
                sessions.push(sid.clone());
            }
        }
        Ok(sessions)
    }

    /// 查询运行状态。
    fn get_status(&self, sid: &SessionId) -> StateResult<StatusView> {
        self.read(sid, |s| Ok(StatusView { status: s.status }))
    }

    /// 对照预期状态执行迁移。
    fn transition_status(
        &self,
        sid: &SessionId,
        from: SessionStatus,
        to: SessionStatus,
    ) -> StateResult<()> {
        self.apply_change(sid, |s| s.transition_locked(from, to))
    }

    /// 按需持久登记命令后入队。
    fn enqueue(&self, req: EnqueueRequest) -> StateResult<EnqueueReceipt> {
        self.admit(req)
    }

    /// 原子领取当前符合条件的前缀。
    fn acquire(&self, req: AcquireRequest) -> StateResult<Vec<AcquiredWork>> {
        self.apply_change(&req.session_id.clone(), |s| {
            self.require_active()?;
            s.acquire(req)
        })
    }

    /// 整批校验后确认接管。
    fn consume(&self, tokens: &[&WorkToken]) -> StateResult<()> {
        let sid = tokens.first().ok_or(StateError::InvalidBatch)?.session_id();
        self.apply_change(sid, |s| s.confirm_batch(tokens))
    }

    /// 释放已安全结束的工作，提交失败时交还令牌。
    fn release(&self, token: WorkToken) -> Result<(), TokenError> {
        self.detach(token.session_id(), |s| s.release(&token))
            .map(|_| ())
            .map_err(|error| TokenError { error, token })
    }

    /// 将未接管的任务原位退回。
    fn requeue(&self, token: WorkToken) -> Result<(), TokenError> {
        self.apply_change(token.session_id(), |s| s.requeue(&token))
            .map_err(|error| TokenError { error, token })
    }

    /// 只撤销主体自己的等待任务，不触发 Runtime 等待者结算。
    fn remove(&self, sid: &SessionId, id: &WorkId) -> StateResult<RemovedWork> {
        self.detach(sid, |s| s.remove(id, queue_principal().as_deref()))
    }

    /// Pending 项直接删除；已领取项经 Waterfall 交给 Runtime 判断，再完成 State 侧后处理。
    fn preempt_cancel<'a>(
        &'a self,
        sid: &'a SessionId,
        id: &'a WorkId,
        principal: &'a str,
    ) -> StateFuture<'a, StateResult<WorkCancelDecision>> {
        Box::pin(async move {
            let removed = with_queue_principal(principal, || {
                self.detach(sid, |s| s.remove(id, Some(principal)))
            });
            match removed {
                Ok(removed) if removed.kind == WorkKind::Prompt => {
                    self.settle_removed_prompt(sid, &removed.id, principal)
                        .await?;
                    Ok(WorkCancelDecision::Removed)
                }
                Ok(_) => Ok(WorkCancelDecision::Removed),
                Err(StateError::NotReady) => {
                    self.dispatch_cancel(WorkCancelRequest {
                        session_id: sid.clone(),
                        work_id: id.clone(),
                        principal: principal.to_owned(),
                        action: WorkCancelAction::CancelUnconfirmed,
                    })
                    .await
                }
                Err(StateError::NotFound | StateError::Forbidden) => {
                    Ok(WorkCancelDecision::NotFound)
                }
                Err(error) => Err(error),
            }
        })
    }

    /// 由 State 明确发起结算，Runtime 监听后更新等待者终态。
    fn settle_removed_prompt<'a>(
        &'a self,
        sid: &'a SessionId,
        id: &'a WorkId,
        principal: &'a str,
    ) -> StateFuture<'a, StateResult<()>> {
        Box::pin(async move {
            self.dispatch_cancel(WorkCancelRequest {
                session_id: sid.clone(),
                work_id: id.clone(),
                principal: principal.to_owned(),
                action: WorkCancelAction::SettleRemoved,
            })
            .await
            .map(|_| ())
        })
    }

    /// 依据调用主体选择受信或公开视图。
    fn list(&self, sid: &SessionId) -> StateResult<QueueView> {
        self.read(sid, |s| Ok(s.view(queue_principal().as_deref())))
    }

    /// 锁内只选定一次并校验主体，锁外取消该次执行；Pending 不参与选择。
    fn abort(&self, sid: &SessionId) -> StateResult<()> {
        let caller = queue_principal();
        let principal = caller.as_deref();
        let signal = self.read(sid, |state| {
            let target = state
                .active_run
                .as_ref()
                .map(|run| (&run.principal, &run.cancel))
                .or_else(|| {
                    state.works.iter().find_map(|work| {
                        work.cancel
                            .as_ref()
                            .map(|token| (&work.req.principal, token))
                    })
                });
            let Some((owner, token)) = target else {
                return Ok(None);
            };
            if principal.is_some_and(|p| p != owner) {
                return Err(StateError::Forbidden);
            }
            Ok(Some(token.clone()))
        })?;
        if let Some(signal) = signal {
            mark_abort_matched();
            signal.cancel();
        }
        Ok(())
    }
}
