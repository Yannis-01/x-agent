//! 管理入口按插件身份绑定后端，同名插件不得覆盖现有注册。

use super::*;

struct Adapter(&'static str, u64);

#[async_trait::async_trait]
impl PluginAdminAdapter for Adapter {
    fn plugin_id(&self) -> &str {
        self.0
    }

    async fn admin_status(&self, plugin_id: &str) -> Result<PluginAdminStatus, PluginAdminError> {
        assert_eq!(plugin_id, self.0);
        Ok(PluginAdminStatus {
            plugin_id: plugin_id.into(),
            revision: self.1,
            active_version: None,
            active_package_sha256: None,
            previous_version: None,
            previous_package_sha256: None,
            state_sha256: None,
            requires_state_migration: false,
        })
    }

    async fn preview_plugin_admin(
        &self,
        _: &PluginAdminCommand,
    ) -> Result<PluginAdminStatus, PluginAdminError> {
        unreachable!("status test must not preview")
    }

    async fn apply_plugin_admin(
        &self,
        _: PluginAdminCommand,
    ) -> Result<PluginAdminStatus, PluginAdminError> {
        unreachable!("status test must not mutate")
    }

    async fn prepare_plugin_admin_baseline(
        &self,
        _: &PluginAdminCommand,
        _: bool,
    ) -> Result<(), PluginAdminError> {
        unreachable!("status test must not prepare")
    }

    async fn acquire_plugin_admin_permit(&self) -> OwnedMutexGuard<()> {
        unreachable!("status test must not reserve a mutation permit")
    }

    fn freeze_plugin_admin_automation(&self) {
        unreachable!("status test must not freeze management")
    }
}

#[tokio::test]
async fn multiple_backends_keep_independent_state_and_reject_duplicate_plugin_ids() {
    let mut registry = PluginAdminRegistry::default();
    assert!(registry.is_empty());
    registry.register(Adapter("fixtures.worker", 7)).unwrap();
    registry.register(Adapter("fixtures.wasi", 12)).unwrap();
    assert!(!registry.is_empty());
    assert!(registry.register(Adapter("fixtures.worker", 99)).is_err());
    assert!(registry.get("fixtures.unknown").is_none());
    for (id, expected) in [("fixtures.worker", 7), ("fixtures.wasi", 12)] {
        let view = registry.get(id).unwrap().admin_status(id).await.unwrap();
        assert_eq!(view.revision, expected);
    }
}

#[test]
fn manual_health_targets_are_bounded_to_registered_plugins() {
    let mut registry = PluginAdminRegistry::default();
    for plugin in ["fixtures.z", "fixtures.b", "fixtures.a"] {
        registry.register(Adapter(plugin, 0)).unwrap();
    }
    let (targets, truncated) = registry.health_targets(2);
    assert!(truncated);
    assert_eq!(
        targets
            .iter()
            .map(|target| target.plugin_id())
            .collect::<Vec<_>>(),
        ["fixtures.a", "fixtures.b"]
    );
    let (targets, truncated) = registry.health_targets(3);
    assert_eq!(targets.len(), 3);
    assert!(!truncated);
}

#[tokio::test]
async fn mutation_permit_and_recovery_freeze_are_scoped_to_each_registered_plugin() {
    let native = PluginAdminMutation::default();
    let native_supervisor = native.clone();
    let wasi = PluginAdminMutation::default();
    let permit = native.acquire().await;
    assert!(native_supervisor.try_acquire().is_none());
    assert!(wasi.try_acquire().is_some());
    native.freeze();
    assert!(native_supervisor.is_frozen());
    assert!(!wasi.is_frozen());
    drop(permit);
    assert!(native_supervisor.try_acquire().is_some());
}
