//! 从已经生效的插件装配计划投影 Worker 的服务依赖。

use codeagent_plugin_extension_management::PluginLoad;
use codeagent_plugin_runtime_diagnostics::worker_dependencies::OptionalDependencyDiagnostic;
pub(in crate::service) use codeagent_plugin_runtime_diagnostics::worker_dependencies::{
    PluginDependencies, WorkerDependencyRole,
};

pub(in crate::service) fn summarize(plan: &PluginLoad) -> PluginDependencies {
    PluginDependencies::from_counts(
        plan.bindings.len(),
        plan.unavailable_optional_services.len(),
    )
}

pub(in crate::service) fn optional_dependency_diagnostic(
    plan: &PluginLoad,
    role: WorkerDependencyRole,
) -> Option<OptionalDependencyDiagnostic> {
    OptionalDependencyDiagnostic::from_provider_availability(
        role,
        plan.unavailable_optional_services
            .iter()
            .map(|gap| !gap.available_versions.is_empty()),
    )
}

#[cfg(test)]
#[path = "../../../tests/unit/service/worker_health/dependencies/tests.rs"]
mod tests;
