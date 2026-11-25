//! 从路由目录解析候选集合，并在实际启动前重新确认计划和服务就绪状态。

use super::*;
use std::collections::btree_map::Entry;

impl PluginRouter {
    /// 注册由宿主静态装配且已经就绪的服务。活跃版本不可原地更改内建服务版本。
    pub fn register_builtin_service(
        &mut self,
        name: &str,
        version: &str,
    ) -> Result<(), DependencyError> {
        let parsed = Version::parse(version)
            .ok()
            .filter(|_| !name.trim().is_empty())
            .ok_or_else(|| DependencyError::InvalidBuiltin {
                name: name.to_owned(),
                version: version.to_owned(),
            })?;
        match self.builtin_services.entry(name.to_owned()) {
            Entry::Vacant(entry) => {
                entry.insert(parsed);
                Ok(())
            }
            Entry::Occupied(entry) if entry.get() == &parsed => Ok(()),
            Entry::Occupied(_) => Err(DependencyError::DuplicateBuiltin(name.to_owned())),
        }
    }

    /// 根据显式候选和现有路由生成计划，不改变运行实例。
    pub fn resolve_dependencies(&self, request: &LoadRequest) -> Result<LoadPlan, DependencyError> {
        let mut selected = BTreeMap::new();
        let mut manifests = BTreeMap::new();
        for plugin in &request.candidates {
            if selected.insert(plugin.plugin_id.as_str(), plugin).is_some() {
                return Err(DependencyError::DuplicateSelection(
                    plugin.plugin_id.clone(),
                ));
            }
            let record = self
                .record(&plugin.plugin_id, &plugin.version)
                .ok()
                .filter(|record| record.state != RouteState::Revoked)
                .ok_or_else(|| DependencyError::CandidateUnavailable(plugin.clone()))?;
            manifests.insert(plugin.clone(), &record.manifest);
        }
        for (plugin, version) in &self.current {
            // 候选只替换显式指定的插件，其余已发布版本仍参与冲突和依赖解析。
            if !selected.contains_key(plugin.as_str()) {
                let record = self
                    .record(plugin, version)
                    .expect("current route is registered");
                manifests.insert(
                    PluginIdentity::new(plugin.as_str(), version.as_str()),
                    &record.manifest,
                );
            }
        }

        let mut entries = Vec::new();
        for load in crate::dependencies::resolve(&manifests, &self.builtin_services)? {
            if selected.contains_key(load.plugin.plugin_id.as_str()) {
                entries.push(load);
                continue;
            }
            let active = self
                .record(&load.plugin.plugin_id, &load.plugin.version)
                .expect("current route is registered");
            // 已启动插件持有固定 Service 绑定；依赖方必须显式纳入替换计划。
            if active
                .load_entry
                .as_ref()
                .is_none_or(|previous| previous.bindings != load.bindings)
            {
                return Err(DependencyError::RebindRequired(load.plugin));
            }
        }
        Ok(LoadPlan {
            request: request.clone(),
            entries,
        })
    }

    /// 同步装配开始前核对计划和依赖。异步装配使用 `start_candidate_from_plan`。
    pub fn start_from_plan(
        &mut self,
        plan: &LoadPlan,
        plugin: &PluginIdentity,
    ) -> Result<(), RouteError> {
        self.verify_load_plan(plan)?;
        self.start_validated(plan, plugin, None)
    }

    pub(super) fn plan_single_start(
        &self,
        plugin_id: &str,
        version: &str,
    ) -> Result<(PluginIdentity, LoadPlan), RouteError> {
        let record = self.record(plugin_id, version)?;
        if !matches!(record.state, RouteState::Candidate | RouteState::Disabled) {
            return Err(RouteError::InvalidState);
        }
        let plugin = PluginIdentity::new(plugin_id, version);
        let plan = self.resolve_dependencies(&LoadRequest::new([plugin.clone()]))?;
        Ok((plugin, plan))
    }

    pub(super) fn start_validated(
        &mut self,
        plan: &LoadPlan,
        plugin: &PluginIdentity,
        instance: Option<Arc<()>>,
    ) -> Result<(), RouteError> {
        let entry = self.ready_load_entry(plan, plugin)?;
        let record = self.record_mut(&plugin.plugin_id, &plugin.version)?;
        if !matches!(record.state, RouteState::Candidate | RouteState::Disabled) {
            return Err(RouteError::InvalidState);
        }
        record
            .lifecycle
            .transition(LifecycleState::Starting)
            .map_err(|_| RouteError::InvalidState)?;
        record.state = RouteState::Candidate;
        record.load_entry = Some(entry.clone());
        record.instance = instance;
        Ok(())
    }

    /// 在进程准备前核对固定候选的装配与依赖就绪，不登记启动批次。
    pub fn preflight_candidate_start(
        &self,
        plugin_id: &str,
        version: &str,
    ) -> Result<(), RouteError> {
        let (plugin, plan) = self.plan_single_start(plugin_id, version)?;
        self.ready_load_entry(&plan, &plugin).map(|_| ())
    }

    fn ready_load_entry<'a>(
        &self,
        plan: &'a LoadPlan,
        plugin: &PluginIdentity,
    ) -> Result<&'a PluginLoad, RouteError> {
        let entry = plan
            .entries()
            .iter()
            .find(|entry| &entry.plugin == plugin)
            .ok_or(RouteError::NotFound)?;
        self.ensure_bindings_ready(entry)?;
        Ok(entry)
    }

    /// 查看装配中记录的服务绑定与 Degraded 原因。
    pub fn load_entry(&self, plugin_id: &str, version: &str) -> Result<&PluginLoad, RouteError> {
        self.record(plugin_id, version)?
            .load_entry
            .as_ref()
            .ok_or(RouteError::InvalidState)
    }

    pub(super) fn verify_load_plan(&self, plan: &LoadPlan) -> Result<(), RouteError> {
        if self.resolve_dependencies(&plan.request)? != *plan {
            return Err(RouteError::StaleLoadPlan);
        }
        Ok(())
    }

    pub(super) fn ensure_bindings_ready(&self, entry: &PluginLoad) -> Result<(), RouteError> {
        self.ensure_bindings_available(entry, |_| false)
    }

    pub(super) fn ensure_bindings_available(
        &self,
        entry: &PluginLoad,
        reactivating: impl Fn(&PluginIdentity) -> bool,
    ) -> Result<(), RouteError> {
        for binding in &entry.bindings {
            if let ServiceSource::Plugin(provider) = &binding.source {
                let ready = self
                    .record(&provider.plugin_id, &provider.version)
                    .ok()
                    .is_some_and(|record| {
                        matches!(record.state, RouteState::Candidate | RouteState::Routed)
                            && record.lifecycle.state() == LifecycleState::Active
                    });
                if !ready && !reactivating(provider) {
                    return Err(RouteError::DependencyNotReady(binding.name.clone()));
                }
            }
        }
        Ok(())
    }
}
