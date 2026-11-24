//! 蓝绿切换、路由回滚和排空完成。

use super::*;
use std::collections::BTreeSet;

struct RouteChange {
    next: PluginIdentity,
    next_lifecycle: LifecycleController,
    old: Option<(String, LifecycleController)>,
}

impl PluginRouter {
    /// 将已确认就绪的 Candidate 提升为新 Turn 的路由，旧版本开始排空。
    pub fn promote(&mut self, plugin_id: &str, version: &str) -> Result<(), RouteError> {
        self.require_active_candidate(plugin_id, version)?;
        let plan = self
            .resolve_dependencies(&LoadRequest::new([PluginIdentity::new(plugin_id, version)]))?;
        self.promote_plan(&plan)
    }

    /// 所有候选就绪且绑定仍与装配计划一致后，一次更新新 Turn 的整组路由。
    pub fn promote_plan(&mut self, plan: &LoadPlan) -> Result<(), RouteError> {
        self.verify_load_plan(plan)?;
        let mut changes = Vec::with_capacity(plan.entries().len());
        for entry in plan.entries() {
            let plugin = &entry.plugin;
            self.require_active_candidate(&plugin.plugin_id, &plugin.version)?;
            if self.load_entry(&plugin.plugin_id, &plugin.version)? != entry {
                return Err(RouteError::StaleLoadPlan);
            }
            self.ensure_bindings_ready(entry)?;
            changes.push(self.prepare_route_change(plugin.clone())?);
        }

        // 先校验并预计算全部生命周期变化，再在同一个独占操作中发布。
        for change in changes {
            if let Some((previous, _)) = &change.old {
                self.previous
                    .insert(change.next.plugin_id.clone(), previous.clone());
            }
            self.apply_route_change(change);
        }
        Ok(())
    }

    fn require_active_candidate(&self, plugin_id: &str, version: &str) -> Result<(), RouteError> {
        let record = self.record(plugin_id, version)?;
        if record.state == RouteState::Candidate
            && record.lifecycle.state() == LifecycleState::Active
        {
            Ok(())
        } else {
            Err(RouteError::InvalidState)
        }
    }

    /// 恢复上一条仍在排空的路由。应用层需串行协调同一插件的 Host 停止与路由回滚，
    /// 先确认旧实例可用，并完成需要的状态回滚。
    pub fn rollback(
        &mut self,
        plugin_id: &str,
        expected_version: &str,
    ) -> Result<String, RouteError> {
        let current = LoadRequest::new([PluginIdentity::new(plugin_id, expected_version)]);
        let restored = self.rollback_plan(&current)?;
        Ok(restored
            .into_iter()
            .next()
            .expect("single rollback entry")
            .version)
    }

    /// 回滚一组版本。应用层先确保每个旧实例及其状态仍可恢复，再调用路由切换。
    pub fn rollback_plan(
        &mut self,
        current: &LoadRequest,
    ) -> Result<Vec<PluginIdentity>, RouteError> {
        let mut previous_versions = Vec::with_capacity(current.candidates.len());
        for plugin in &current.candidates {
            if self.routed_version(&plugin.plugin_id)? != plugin.version {
                return Err(RouteError::StaleRoute);
            }
            let previous = self
                .previous
                .get(&plugin.plugin_id)
                .ok_or(RouteError::InvalidState)?;
            let record = self.record(&plugin.plugin_id, previous)?;
            if record.state != RouteState::Draining
                || record.lifecycle.state() != LifecycleState::Draining
            {
                return Err(RouteError::InvalidState);
            }
            previous_versions.push(PluginIdentity::new(&plugin.plugin_id, previous));
        }
        let reactivating: BTreeSet<_> = previous_versions.iter().cloned().collect();
        let plan = self.resolve_dependencies(&LoadRequest::new(previous_versions))?;
        let mut changes = Vec::with_capacity(plan.entries().len());
        for entry in plan.entries() {
            if self.load_entry(&entry.plugin.plugin_id, &entry.plugin.version)? != entry {
                return Err(RouteError::StaleLoadPlan);
            }
            self.ensure_bindings_available(entry, |provider| reactivating.contains(provider))?;
            changes.push(self.prepare_route_change(entry.plugin.clone())?);
        }

        let mut restored = Vec::with_capacity(changes.len());
        for change in changes {
            self.previous.remove(&change.next.plugin_id);
            restored.push(change.next.clone());
            self.apply_route_change(change);
        }
        Ok(restored)
    }

    /// 查询该版本还有多少活动 Turn。调用方据此等待或按策略暂停对应 Turn。
    pub fn pinned_turn_count(&self, plugin_id: &str, version: &str) -> Result<usize, RouteError> {
        self.record(plugin_id, version)?;
        Ok(self
            .turn_pins
            .values()
            .filter(|pins| pins.get(plugin_id).is_some_and(|pinned| pinned == version))
            .count())
    }

    /// Host 完成排空和停止后记录终态。仍有版本固定记录时保持排空。
    pub fn complete_drain(&mut self, plugin_id: &str, version: &str) -> Result<(), RouteError> {
        let pending = self.pinned_turn_count(plugin_id, version)?;
        let record = self.record_mut(plugin_id, version)?;
        if !matches!(record.state, RouteState::Draining | RouteState::Revoked)
            || record.lifecycle.state() != LifecycleState::Draining
        {
            return Err(RouteError::InvalidState);
        }
        if pending != 0 {
            return Err(RouteError::DrainInProgress);
        }
        record
            .lifecycle
            .transition(LifecycleState::Stopped)
            .map_err(|_| RouteError::InvalidState)?;
        if record.state == RouteState::Draining {
            record.state = RouteState::Disabled;
        }
        record.instance = None;
        if self
            .previous
            .get(plugin_id)
            .is_some_and(|previous| previous == version)
        {
            self.previous.remove(plugin_id);
        }
        Ok(())
    }

    fn prepare_route_change(&self, next: PluginIdentity) -> Result<RouteChange, RouteError> {
        let mut next_lifecycle = self
            .record(&next.plugin_id, &next.version)?
            .lifecycle
            .clone();
        if next_lifecycle.state() == LifecycleState::Draining {
            next_lifecycle
                .transition(LifecycleState::Active)
                .map_err(|_| RouteError::InvalidState)?;
        }
        let old = if let Some(old) = self.current.get(&next.plugin_id) {
            let old_record = self.record(&next.plugin_id, old)?;
            if old_record.state != RouteState::Routed {
                return Err(RouteError::InvalidState);
            }
            let mut old_lifecycle = old_record.lifecycle.clone();
            old_lifecycle
                .transition(LifecycleState::Draining)
                .map_err(|_| RouteError::InvalidState)?;
            Some((old.clone(), old_lifecycle))
        } else {
            None
        };
        Ok(RouteChange {
            next,
            next_lifecycle,
            old,
        })
    }

    fn apply_route_change(&mut self, change: RouteChange) {
        let RouteChange {
            next,
            next_lifecycle,
            old,
        } = change;
        if let Some((old_version, old_lifecycle)) = old {
            let old_record = self
                .record_mut(&next.plugin_id, &old_version)
                .expect("validated previous route");
            old_record.lifecycle = old_lifecycle;
            old_record.state = RouteState::Draining;
        }
        let next_record = self
            .record_mut(&next.plugin_id, &next.version)
            .expect("validated new route");
        next_record.lifecycle = next_lifecycle;
        next_record.state = RouteState::Routed;
        self.current.insert(next.plugin_id, next.version);
    }
}
