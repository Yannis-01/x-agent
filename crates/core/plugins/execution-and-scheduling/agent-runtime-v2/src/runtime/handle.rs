//! 绑定实例代次的控制与等待接口。关闭后仍可读取该代次保留的报告。

use super::*;
use std::sync::Weak;

/// 控制指向固定代次；即使同一会话重建，也不会误取消新实例。
pub struct AgentHandle<H: LoopHandle = <DefaultLoopFactory as LoopFactory>::Handle> {
    instance: Arc<Instance<H>>,
    registry: Weak<Mutex<Registry<H>>>,
}
impl<H: LoopHandle> Clone for AgentHandle<H> {
    fn clone(&self) -> Self {
        Self {
            instance: self.instance.clone(),
            registry: self.registry.clone(),
        }
    }
}
impl<H: LoopHandle + 'static> AgentHandle<H> {
    pub(super) fn new(instance: Arc<Instance<H>>, registry: &Directory<H>) -> Self {
        Self {
            instance,
            registry: Arc::downgrade(registry),
        }
    }
    /// 返回获取句柄时绑定的实例身份。
    pub fn identity(&self) -> &AgentIdentity {
        &self.instance.context.identity
    }
    /// 读取此代次的实例快照及活动 Loop 的实时状态。
    pub fn status(&self) -> AgentSnapshot {
        self.instance.snapshot()
    }
    /// 订阅最新快照，watch 允许合并中间状态。
    pub fn subscribe_status(&self) -> watch::Receiver<AgentSnapshot> {
        self.instance.updates.subscribe()
    }
    /// 控制操作前比较实例引用，区分已释放与已被新代次替换的情况。
    fn verify_generation(&self) -> Result<(), AgentError> {
        if let Some(registry) = self.registry.upgrade() {
            let registry = registry.lock().unwrap();
            match registry.entries.get(&self.instance.slot) {
                Some(Entry::Live(i)) if Arc::ptr_eq(i, &self.instance) => return Ok(()),
                Some(_) => return Err(AgentError::StaleInstance),
                None => {}
            }
        }
        Err(AgentError::Disposed)
    }
    /// 取消此代次正在运行的一项，已排队输入保留。
    pub async fn abort(&self) -> Result<AbortReceipt, AgentError> {
        self.verify_generation()?;
        self.instance.request_abort(None)
    }
    /// 只取消指定 Run，目标已切换时返回 StaleRun。
    pub async fn abort_run(&self, run_id: RunId) -> Result<AbortReceipt, AgentError> {
        self.verify_generation()?;
        self.instance.request_abort(Some(&run_id))
    }
    /// 停止受理、取消活动及排队工作，worker 退出后移除属于本代次的映射。
    pub async fn dispose(&self) -> Result<(), AgentError> {
        match self.verify_generation() {
            Ok(()) => {}
            Err(AgentError::Disposed) if self.status().status == AgentStatus::Disposed => {
                return Ok(());
            }
            Err(e) => return Err(e),
        }
        self.instance.begin_close(ShutdownMode::AbortActive);
        self.instance.join().await?;
        if let Some(registry) = self.registry.upgrade() {
            let mut registry = registry.lock().unwrap();
            if matches!(registry.entries.get(&self.instance.slot),Some(Entry::Live(i)) if Arc::ptr_eq(i,&self.instance))
            {
                registry.entries.remove(&self.instance.slot);
            }
        }
        Ok(())
    }
    /// 等待实例空闲；故障或关闭会提前结束等待。
    pub async fn wait_idle(&self) -> Result<(), AgentError> {
        let mut changes = self.subscribe_status();
        loop {
            match changes.borrow_and_update().status {
                AgentStatus::Idle => return Ok(()),
                AgentStatus::Faulted => return Err(AgentError::InstanceFaulted),
                AgentStatus::Disposed => return Err(AgentError::Disposed),
                AgentStatus::Disposing => return Err(AgentError::Closing),
                _ => {}
            }
            changes.changed().await.map_err(|_| AgentError::Disposed)?;
        }
    }
    /// 根据受理回执等待输入终态，包含未进入 Loop 的输入。
    pub async fn wait(&self, id: SubmissionId) -> Result<SubmissionReport, AgentError> {
        self.wait_report(Key::Submission(id)).await
    }
    /// 根据已分配的 RunId 获取执行报告，启动失败以调度错误返回。
    pub async fn wait_run(&self, id: RunId) -> Result<RunReport, AgentError> {
        let report = self.wait_report(Key::Run(id)).await?;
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
    async fn wait_report(&self, key: Key) -> Result<SubmissionReport, AgentError> {
        let mut terminal = {
            let mut state = self.instance.state.lock().unwrap();
            self.instance.prune(&mut state);
            if let Some((_, report)) = state.history.iter().find(|(_, r)| key.matches(r)) {
                return Ok(report.clone());
            }
            let submission = match &key {
                Key::Submission(id)
                    if state.queue.iter().any(|q| &q.id == id)
                        || state.active.as_ref().is_some_and(|a| &a.submission == id) =>
                {
                    Some(id.clone())
                }
                Key::Submission(_) => None,
                Key::Run(id) => state
                    .active
                    .as_ref()
                    .filter(|a| &a.run == id)
                    .map(|a| a.submission.clone()),
            };
            if let Some(id) = submission {
                state
                    .waiters
                    .entry(id)
                    .or_insert_with(|| watch::channel(None).0)
                    .subscribe()
            } else {
                let (id, kind, max) = match &key {
                    Key::Submission(id) => (id.as_str(), 's', state.submissions),
                    Key::Run(id) => (id.as_str(), 'r', state.runs),
                };
                let prefix = format!("{}-{kind}", self.identity().agent_instance_id);
                let issued = id
                    .strip_prefix(&prefix)
                    .and_then(|s| s.parse::<u64>().ok().filter(|n| s == n.to_string()))
                    .is_some_and(|n| n > 0 && n <= max);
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
enum Key {
    Submission(SubmissionId),
    Run(RunId),
}
impl Key {
    fn matches(&self, report: &SubmissionReport) -> bool {
        match self {
            Self::Submission(id) => id == &report.submission_id,
            Self::Run(id) => Some(id) == report.run_id.as_ref(),
        }
    }
}
