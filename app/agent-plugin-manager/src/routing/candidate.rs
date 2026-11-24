//! 跨异步启动边界绑定候选实例及其就绪结果。

use super::*;

/// 该句柄标识路由器中一次特定的候选启动。每次重启都会取得不同身份。
#[derive(Clone, Debug)]
#[must_use]
pub struct CandidateAttempt {
    plugin: PluginIdentity,
    identity: Arc<()>,
}

impl CandidateAttempt {
    pub fn plugin(&self) -> &PluginIdentity {
        &self.plugin
    }

    pub(super) fn matches(&self, record: &RouteRecord) -> bool {
        record
            .instance
            .as_ref()
            .is_some_and(|identity| Arc::ptr_eq(&self.identity, identity))
    }
}

impl PluginRouter {
    /// 登记单个候选的启动，监督器持有返回值直到握手及启动探测完成。
    pub fn start_candidate(
        &mut self,
        plugin_id: &str,
        version: &str,
    ) -> Result<CandidateAttempt, RouteError> {
        let (plugin, plan) = self.plan_single_start(plugin_id, version)?;
        self.track_start(&plan, &plugin)
    }

    /// 按组装配时复用经过校验的加载计划，保持原依赖顺序。
    pub fn start_candidate_from_plan(
        &mut self,
        plan: &LoadPlan,
        plugin: &PluginIdentity,
    ) -> Result<CandidateAttempt, RouteError> {
        self.verify_load_plan(plan)?;
        self.track_start(plan, plugin)
    }

    fn track_start(
        &mut self,
        plan: &LoadPlan,
        plugin: &PluginIdentity,
    ) -> Result<CandidateAttempt, RouteError> {
        let attempt = CandidateAttempt {
            plugin: plugin.clone(),
            identity: Arc::new(()),
        };
        self.start_validated(plan, plugin, Some(Arc::clone(&attempt.identity)))?;
        Ok(attempt)
    }

    /// 监督器在握手、健康检查和服务注册完成后报告就绪。
    pub fn confirm_candidate_ready(
        &mut self,
        attempt: &CandidateAttempt,
    ) -> Result<(), RouteError> {
        self.complete_start(
            &attempt.plugin.plugin_id,
            &attempt.plugin.version,
            Some(&attempt.identity),
            LifecycleState::Active,
        )
    }

    /// 记录对应启动实例的失败，包括就绪后切流前断开连接，允许其清理后重试。
    pub fn fail_candidate(&mut self, attempt: &CandidateAttempt) -> Result<(), RouteError> {
        self.complete_start(
            &attempt.plugin.plugin_id,
            &attempt.plugin.version,
            Some(&attempt.identity),
            LifecycleState::Failed,
        )
    }

    pub(super) fn complete_start(
        &mut self,
        plugin_id: &str,
        version: &str,
        identity: Option<&Arc<()>>,
        next: LifecycleState,
    ) -> Result<(), RouteError> {
        let record = self.record(plugin_id, version)?;
        match (identity, record.instance.as_ref()) {
            // 实例身份独立于插件版本和软件目录。旧实例即使和新实例同版本也无法代报结果。
            (Some(expected), Some(current))
                if record.state == RouteState::Candidate && Arc::ptr_eq(expected, current) => {}
            (Some(_), _) => return Err(RouteError::StaleCandidateAttempt),
            (None, Some(_)) => return Err(RouteError::InvalidState),
            (None, None) => {}
        }
        if record.state != RouteState::Candidate {
            return Err(RouteError::InvalidState);
        }
        let next = match (record.lifecycle.state(), next) {
            (LifecycleState::Starting, LifecycleState::Active) => {
                let entry = record.load_entry.as_ref().ok_or(RouteError::InvalidState)?;
                self.ensure_bindings_ready(entry)?;
                LifecycleState::Active
            }
            (LifecycleState::Active, LifecycleState::Active) if identity.is_some() => {
                let entry = record.load_entry.as_ref().ok_or(RouteError::InvalidState)?;
                return self.ensure_bindings_ready(entry);
            }
            (LifecycleState::Starting, LifecycleState::Failed) => LifecycleState::Failed,
            (LifecycleState::Active, LifecycleState::Failed) if identity.is_some() => {
                LifecycleState::Unhealthy
            }
            _ => return Err(RouteError::InvalidState),
        };
        let current = self.record_mut(plugin_id, version)?;
        current
            .lifecycle
            .transition(next)
            .map_err(|_| RouteError::InvalidState)?;
        // 切流前保留就绪实例的句柄，便于监督器在连接断开时取消候选资格。
        if next != LifecycleState::Active {
            current.instance = None;
        }
        Ok(())
    }
}
