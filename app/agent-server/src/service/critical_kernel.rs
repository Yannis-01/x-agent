//! 服务端为原生 Kernel 插件绑定产品授权和存储契约。

use super::{PersistenceService, critical_policy::PolicyService};
use agent_kernel::KernelPrerequisite;
pub(crate) use agent_kernel::KernelService;

pub(super) type KernelPlugin = agent_kernel::KernelPlugin<PolicyService, PersistenceService>;

impl KernelPrerequisite for PolicyService {
    fn is_active(&self) -> bool {
        PolicyService::is_active(self)
    }
}

#[cfg(test)]
pub(crate) async fn closed_fixture() -> std::sync::Arc<KernelService> {
    use super::{builtin_runtime::BuiltinRuntime, critical_policy::PolicyPlugin};
    use agent_contracts::PluginId;
    use cordis_kernel::Service;

    let mut runtime = BuiltinRuntime::new();
    runtime
        .mount(
            PluginId::from(PersistenceService::NAME),
            agent_storage_sqlite::SqliteStoragePlugin,
            PersistenceService::open_in_memory().unwrap(),
        )
        .await
        .unwrap();
    runtime
        .mount(
            PluginId::from(PolicyService::NAME),
            PolicyPlugin::default(),
            Default::default(),
        )
        .await
        .unwrap();
    runtime
        .mount(PluginId::from(KernelService::NAME), KernelPlugin::new(), ())
        .await
        .unwrap();
    let service = runtime.service::<KernelService>().unwrap();
    runtime.shutdown().await.unwrap();
    service
}

#[cfg(test)]
#[path = "../../tests/unit/service/critical_kernel/tests.rs"]
mod tests;
