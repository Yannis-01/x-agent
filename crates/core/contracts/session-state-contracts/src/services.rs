//! 同步服务边界，一次调用最多提交一次会话变更。
use crate::{events::WorkCancelDecision, types::*};
use cordis_plugin_sdk::Service;
use core_contracts::SessionId;
use std::{future::Future, pin::Pin};

/// Session State 异步跨插件调用的装箱 future。
pub type StateFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait SessionStateApi: Send + Sync {
    /// 登记一个已创建或已恢复的会话，使其在尚未提交工作时也有状态记录。
    fn register_session(&self, sid: &SessionId) -> StateResult<()>;
    /// 列出当前代次中仍处于开放状态的会话。
    fn list_sessions(&self) -> StateResult<Vec<SessionId>>;
    /// 读取会话状态。
    fn get_status(&self, sid: &SessionId) -> StateResult<StatusView>;
    /// 对照原状态提交一次合法迁移。
    fn transition_status(
        &self,
        sid: &SessionId,
        from: SessionStatus,
        to: SessionStatus,
    ) -> StateResult<()>;
    /// 在队尾受理新的输入或命令意图。
    fn enqueue(&self, req: EnqueueRequest) -> StateResult<EnqueueReceipt>;
    /// 原子校验并领取符合条件的连续前缀。
    fn acquire(&self, req: AcquireRequest) -> StateResult<Vec<AcquiredWork>>;
    /// 确认已经按序接管的完整批次。
    fn consume(&self, tokens: &[&WorkToken]) -> StateResult<()>;
    /// 安全退出后释放占用。
    fn release(&self, token: WorkToken) -> Result<(), TokenError>;
    /// 将尚未接管的任务退回原位。
    fn requeue(&self, token: WorkToken) -> Result<(), TokenError>;
    /// 撤销当前主体尚未被领取的客户任务。
    fn remove(&self, sid: &SessionId, id: &WorkId) -> StateResult<RemovedWork>;
    /// 撤销当前主体的一项工作：Pending 直接删除，已领取项经 Waterfall 通知 Runtime。
    fn preempt_cancel<'a>(
        &'a self,
        sid: &'a SessionId,
        id: &'a WorkId,
        principal: &'a str,
    ) -> StateFuture<'a, StateResult<WorkCancelDecision>>;
    /// 结算已被 State 删除的 Prompt 等待者。
    fn settle_removed_prompt<'a>(
        &'a self,
        sid: &'a SessionId,
        id: &'a WorkId,
        principal: &'a str,
    ) -> StateFuture<'a, StateResult<()>>;
    /// 按调用主体读取客户队列，内部调度者读取完整视图。
    fn list(&self, sid: &SessionId) -> StateResult<QueueView>;
    /// 向当前 Run 或执行中的命令请求取消，不撤销等待项。
    fn abort(&self, sid: &SessionId) -> StateResult<()>;
}

pub struct SessionStateService {
    /// 当前工作区代次唯一的协调入口。
    pub api: Box<dyn SessionStateApi>,
}

impl Service for SessionStateService {
    const NAME: &'static str = "session_state";
}
