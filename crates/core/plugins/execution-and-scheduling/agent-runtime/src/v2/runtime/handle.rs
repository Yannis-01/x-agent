//! 绑定实例代次的控制与等待接口。关闭后仍可读取该代次保留的报告。

use super::*;
use std::sync::Weak;

/// 控制指向固定代次；即使同一会话重建，也不会误取消新实例。
pub struct AgentHandle<H: LoopHandle + 'static = <DefaultLoopFactory as LoopFactory>::Handle> {
    agent_instance: Arc<AgentInstance<H>>,
    registry_handle: Weak<Mutex<AgentRegistry<H>>>,
}
impl<H: LoopHandle + 'static> Clone for AgentHandle<H> {
    fn clone(&self) -> Self {
        Self {
            agent_instance: self.agent_instance.clone(),
            registry_handle: self.registry_handle.clone(),
        }
    }
}
impl<H: LoopHandle + 'static> AgentHandle<H> {
    pub(super) fn new(
        agent_instance: Arc<AgentInstance<H>>,
        registry_handle: &AgentRegistryHandle<H>,
    ) -> Self {
        Self {
            agent_instance,
            registry_handle: Arc::downgrade(registry_handle),
        }
    }
    /// 返回获取句柄时绑定的实例身份。
    pub fn identity(&self) -> &AgentIdentity {
        &self.agent_instance.identity
    }
    /// 读取此代次的实例快照及活动 Loop 的实时状态。
    pub fn status(&self) -> AgentSnapshot {
        self.agent_instance.snapshot()
    }
    /// 对外查询包装：只含身份与由 AgentState 动态计算的 idle/busy/requires_action。
    pub fn snapshot_view(&self) -> AgentSnapshot {
        self.agent_instance.snapshot_view()
    }
    /// 订阅状态机持久化的 `AgentState`；watch 允许合并中间状态。
    pub fn subscribe_state(&self) -> watch::Receiver<AgentState> {
        self.agent_instance.subscribe_state()
    }
    /// 控制操作前比较实例引用，区分已释放与已被新代次替换的情况。
    fn verify_current_generation(&self) -> Result<(), AgentError> {
        if let Some(registry_handle) = self.registry_handle.upgrade() {
            let registry = registry_handle.lock().unwrap();
            match registry.entries.get(&self.agent_instance.session_id) {
                Some(current) if Arc::ptr_eq(current, &self.agent_instance) => return Ok(()),
                Some(_) => return Err(AgentError::StaleInstance),
                None => {}
            }
        }
        Err(AgentError::Disposed)
    }
    pub(super) fn active_run(&self) -> Result<Option<RunId>, AgentError> {
        self.verify_current_generation()?;
        Ok(self
            .agent_instance
            .state
            .lock()
            .unwrap()
            .active_run
            .as_ref()
            .map(|run| run.run_id.clone()))
    }
    /// 取消此代次正在运行的一项，已排队输入保留。
    pub async fn abort(&self) -> Result<AbortReceipt, AgentError> {
        self.verify_current_generation()?;
        self.agent_instance.request_abort(None)
    }
    /// 只取消指定 Run，目标已切换时返回 StaleRun。
    pub async fn abort_run(&self, run_id: RunId) -> Result<AbortReceipt, AgentError> {
        self.verify_current_generation()?;
        self.agent_instance.request_abort(Some(&run_id))
    }
    /// 停止受理、取消活动及排队工作，worker 退出后移除属于本代次的映射。
    ///
    /// 实例已从注册表移除时按幂等成功处理；被新代次替换才是过期句柄。
    pub async fn dispose(&self) -> Result<(), AgentError> {
        if let Some(registry_handle) = self.registry_handle.upgrade() {
            let registry = registry_handle.lock().unwrap();
            match registry.entries.get(&self.agent_instance.session_id) {
                Some(current) if Arc::ptr_eq(current, &self.agent_instance) => {}
                Some(_) => return Err(AgentError::StaleInstance),
                None => return Ok(()),
            }
        } else {
            return Err(AgentError::Disposed);
        }
        self.agent_instance
            .begin_shutdown(ShutdownMode::AbortActive);
        self.agent_instance.join_worker().await?;
        if let Some(registry_handle) = self.registry_handle.upgrade() {
            let mut registry = registry_handle.lock().unwrap();
            if registry
                .entries
                .get(&self.agent_instance.session_id)
                .is_some_and(|current| Arc::ptr_eq(current, &self.agent_instance))
            {
                registry.entries.remove(&self.agent_instance.session_id);
            }
        }
        Ok(())
    }
    /// 等待实例空闲；关闭或故障会提前结束等待。
    pub async fn wait_idle(&self) -> Result<(), AgentError> {
        let mut changes = self.subscribe_state();
        loop {
            if self.agent_instance.idle_state()? {
                return Ok(());
            }
            changes.changed().await.map_err(|_| AgentError::Disposed)?;
        }
    }
    /// 根据受理回执等待输入终态，包含未进入 Loop 的输入。
    pub async fn wait(&self, id: SubmissionId) -> Result<SubmissionReport, AgentError> {
        self.await_report(ReportKey::Submission(id)).await
    }
    /// 根据已分配的 RunId 获取执行报告，启动失败以调度错误返回。
    pub async fn wait_run(&self, id: RunId) -> Result<RunReport, AgentError> {
        let report = self.await_report(ReportKey::Run(id)).await?;
        match report.outcome {
            SubmissionOutcome::Executed(run) => Ok(run),
            SubmissionOutcome::CancelledBeforeStart => Err(AgentError::CancelledBeforeStart),
            SubmissionOutcome::NotProcessed(_) => Err(report
                .errors
                .first()
                .copied()
                .unwrap_or(AgentError::InstanceFaulted)),
        }
    }
    /// 在同一临界区查询历史并订阅未完成输入，避免结算发生在两者之间。
    async fn await_report(&self, key: ReportKey) -> Result<SubmissionReport, AgentError> {
        let mut terminal = {
            let mut state = self.agent_instance.state.lock().unwrap();
            self.agent_instance.prune_expired_reports(&mut state);
            if let Some((_, report)) = state
                .settled_reports
                .iter()
                .find(|(_, report)| key.matches(report))
            {
                return Ok(report.clone());
            }
            let submission_id = match &key {
                ReportKey::Submission(id)
                    if state.followup.contains(id)
                        || state.steer.contains(id)
                        || state
                            .active_run
                            .as_ref()
                            .is_some_and(|run| &run.submission_id == id) =>
                {
                    Some(id.clone())
                }
                ReportKey::Submission(_) => None,
                ReportKey::Run(id) => state
                    .active_run
                    .as_ref()
                    .filter(|run| &run.run_id == id)
                    .map(|run| run.submission_id.clone()),
            };
            if let Some(submission_id) = submission_id {
                state
                    .report_waiters
                    .entry(submission_id)
                    .or_insert_with(|| watch::channel(None).0)
                    .subscribe()
            } else {
                let (id, kind, issued_max) = match &key {
                    ReportKey::Submission(id) => (id.as_str(), 's', state.next_submission_seq),
                    ReportKey::Run(id) => (id.as_str(), 'r', state.next_run_seq),
                };
                let prefix = format!("{}-{kind}", self.identity().agent_instance_id);
                let issued = id
                    .strip_prefix(&prefix)
                    .and_then(|suffix| {
                        suffix
                            .parse::<u64>()
                            .ok()
                            .filter(|issued| suffix == issued.to_string())
                    })
                    .is_some_and(|issued| issued > 0 && issued <= issued_max);
                return Err(if issued {
                    AgentError::ReportExpired
                } else {
                    AgentError::UnknownId
                });
            }
        };
        let result = terminal
            .wait_for(Option::is_some)
            .await
            .map_err(|_| AgentError::WorkerFaulted)?
            .clone();
        result.ok_or(AgentError::WorkerFaulted)
    }
}

enum ReportKey {
    Submission(SubmissionId),
    Run(RunId),
}
impl ReportKey {
    fn matches(&self, report: &SubmissionReport) -> bool {
        match self {
            Self::Submission(id) => id == &report.submission_id,
            Self::Run(id) => Some(id) == report.run_id.as_ref(),
        }
    }
}
