//! 生产授权与 Turn 执行入口共享同一个 Cordis 实例。

use super::builtin_runtime::BuiltinRuntime;
use super::{
    BuiltinPluginTarget, PersistenceService,
    critical_kernel::{KernelPlugin, KernelService},
    critical_policy::{PolicyPlugin, PolicyService},
};
use crate::ServerState;
use codeagent_plugin_security_checks::{PolicyRule, PolicyRules, PolicyRulesPlugin};
use cordis_rs::{FiberState, Service};
use core_contracts::PluginId;
use std::{io, sync::Arc};

pub(super) async fn mount_execution_services(
    runtime: &mut BuiltinRuntime,
    state: &mut ServerState,
    rules: Vec<PolicyRule>,
) -> io::Result<()> {
    let policy = if rules.is_empty() {
        PolicyPlugin::default()
    } else {
        runtime
            .mount_service::<_, PolicyRules>(PolicyRulesPlugin, rules)
            .await?;
        PolicyPlugin::requiring_rules()
    };
    let policy_id = PluginId::from(PolicyService::NAME);
    runtime
        .mount(policy_id.clone(), policy, state.capability_gateway.clone())
        .await
        .map_err(io::Error::other)?;
    require_active(runtime, &policy_id).await?;
    state.bind_policy(
        runtime
            .service::<PolicyService>()
            .map_err(io::Error::other)?,
    )?;

    let kernel_id = PluginId::from(KernelService::NAME);
    runtime
        .mount(kernel_id.clone(), KernelPlugin::new(), ())
        .await
        .map_err(io::Error::other)?;
    require_active(runtime, &kernel_id).await?;
    state.managed_kernel = Some(
        runtime
            .service::<KernelService>()
            .map_err(io::Error::other)?,
    );
    Ok(())
}

/// 完成账本前确认指定插件对应的真实 Fiber 和当前业务绑定仍然有效。
pub(super) async fn verify_reattachment_target(
    runtime: &BuiltinRuntime,
    state: &ServerState,
    target: BuiltinPluginTarget,
) -> io::Result<()> {
    let service_name = match target {
        BuiltinPluginTarget::Sqlite => PersistenceService::NAME,
        BuiltinPluginTarget::Policy => PolicyService::NAME,
        BuiltinPluginTarget::Kernel => KernelService::NAME,
    };
    require_active(runtime, &PluginId::from(service_name)).await?;
    let attached = match target {
        BuiltinPluginTarget::Sqlite => runtime.service::<PersistenceService>().is_ok(),
        BuiltinPluginTarget::Policy => runtime.service::<PolicyService>().is_ok_and(|service| {
            service.is_active()
                && state
                    .managed_policy()
                    .is_some_and(|bound| Arc::ptr_eq(bound, &service))
        }),
        BuiltinPluginTarget::Kernel => runtime.service::<KernelService>().is_ok_and(|service| {
            service.is_available()
                && state
                    .managed_kernel
                    .as_ref()
                    .is_some_and(|bound| Arc::ptr_eq(bound, &service))
        }),
    };
    if !attached {
        return Err(io::Error::other(format!(
            "critical Cordis service {service_name} is missing its active binding"
        )));
    }
    Ok(())
}

/// 启动复核转入只读维护时，收回业务入口并保留 SQLite 供诊断。
pub(super) async fn retire_execution_services(
    runtime: &mut BuiltinRuntime,
    state: &mut ServerState,
) -> io::Result<()> {
    state.disable_policy();
    state.managed_kernel = None;
    for name in [KernelService::NAME, PolicyService::NAME, PolicyRules::NAME] {
        runtime
            .unmount(&PluginId::from(name))
            .await
            .map_err(io::Error::other)?;
    }
    Ok(())
}

async fn require_active(runtime: &BuiltinRuntime, id: &PluginId) -> io::Result<()> {
    if runtime.settled_state(id).await.map_err(io::Error::other)? != Some(FiberState::Active) {
        return Err(io::Error::other(format!(
            "critical Cordis service {} did not become active",
            id.as_str()
        )));
    }
    Ok(())
}
