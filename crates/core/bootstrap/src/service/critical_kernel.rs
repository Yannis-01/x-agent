//! 服务端为原生 Kernel 插件绑定产品授权和存储契约。

use super::{PersistenceService, critical_policy::PolicyService};
pub(crate) use codeagent_plugin_agent_runtime_v2::v1::agent_loop::KernelService;

pub(super) type KernelPlugin = codeagent_plugin_agent_runtime_v2::v1::agent_loop::KernelPlugin<
    PolicyService,
    PersistenceService,
>;

#[cfg(test)]
pub(crate) async fn closed_fixture() -> std::sync::Arc<KernelService> {
    use super::{builtin_runtime::BuiltinRuntime, critical_policy::PolicyPlugin};
    use cordis_rs::Service;
    use core_contracts::PluginId;

    let mut runtime = BuiltinRuntime::new();
    runtime
        .mount(
            PluginId::from(PersistenceService::NAME),
            codeagent_plugin_session_management::storage::SqliteStoragePlugin,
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
