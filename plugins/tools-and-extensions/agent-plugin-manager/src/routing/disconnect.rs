//! Worker 断连后的路由撤下与版本绑定校验。

use super::*;
use std::collections::BTreeSet;

impl PluginRouter {
    /// 监督器先观察当前实例断连与上一实例就绪，再用两个实例身份提交回滚。
    pub fn rollback_running_attempt(
        &mut self,
        current: &CandidateAttempt,
        previous: &CandidateAttempt,
    ) -> Result<String, RouteError> {
        self.rollback_running_attempts(&[(current, previous)])?;
        Ok(previous.plugin().version.clone())
    }

    /// 校验所有当前与旧实例的身份后，由依赖计划统一提交旧版本路由。
    pub fn rollback_running_attempts(
        &mut self,
        attempts: &[(&CandidateAttempt, &CandidateAttempt)],
    ) -> Result<Vec<PluginIdentity>, RouteError> {
        if attempts.is_empty() {
            return Err(RouteError::InvalidState);
        }
        for (current, previous) in attempts {
            self.require_current_attempt(current)?;
            let active = current.plugin();
            let standby = previous.plugin();
            if active.plugin_id != standby.plugin_id
                || self.previous.get(&active.plugin_id) != Some(&standby.version)
                || !previous.matches(self.record(&standby.plugin_id, &standby.version)?)
            {
                return Err(RouteError::StaleCandidateAttempt);
            }
        }
        self.rollback_plan(&LoadRequest::new(
            attempts.iter().map(|(current, _)| current.plugin().clone()),
        ))
    }

    /// 统一撤下失联的当前实例和所有直接或间接依赖它的活动路由。
    /// 已有 Turn 保持原版本，待应用层处理后完成逻辑排空。
    pub fn withdraw_running_attempt(
        &mut self,
        current: &CandidateAttempt,
    ) -> Result<(), RouteError> {
        self.require_current_attempt(current)?;

        let affected = self.routed_dependents(current.plugin())?;
        let mut changes = Vec::with_capacity(affected.len());
        for plugin in &affected {
            let mut lifecycle = self
                .record(&plugin.plugin_id, &plugin.version)?
                .lifecycle
                .clone();
            lifecycle
                .transition(LifecycleState::Draining)
                .map_err(|_| RouteError::InvalidState)?;
            changes.push((plugin, lifecycle));
        }

        // 预计算全部迁移，在同一 Router 借用中一起发布，避免留下无法再解析的消费方。
        for (plugin, lifecycle) in changes {
            let record = self
                .record_mut(&plugin.plugin_id, &plugin.version)
                .expect("validated routed dependent");
            record.lifecycle = lifecycle;
            record.state = RouteState::Draining;
            record.instance = None;
            self.current.remove(&plugin.plugin_id);
            self.previous.remove(&plugin.plugin_id);
        }
        Ok(())
    }

    fn routed_dependents(
        &self,
        failed: &PluginIdentity,
    ) -> Result<BTreeSet<PluginIdentity>, RouteError> {
        let mut downstream = BTreeMap::<PluginIdentity, Vec<PluginIdentity>>::new();
        for (id, version) in &self.current {
            let entry = self.load_entry(id, version)?;
            for binding in &entry.bindings {
                if let ServiceSource::Plugin(provider) = &binding.source {
                    downstream
                        .entry(provider.clone())
                        .or_default()
                        .push(entry.plugin.clone());
                }
            }
        }
        let mut affected = BTreeSet::new();
        let mut pending = vec![failed.clone()];
        while let Some(plugin) = pending.pop() {
            if let Some(consumers) = downstream.remove(&plugin) {
                pending.extend(consumers);
            }
            affected.insert(plugin);
        }
        Ok(affected)
    }

    fn require_current_attempt(&self, attempt: &CandidateAttempt) -> Result<(), RouteError> {
        let plugin = attempt.plugin();
        if self.routed_version(&plugin.plugin_id).ok() != Some(plugin.version.as_str())
            || !attempt.matches(self.record(&plugin.plugin_id, &plugin.version)?)
        {
            return Err(RouteError::StaleCandidateAttempt);
        }
        Ok(())
    }
}
