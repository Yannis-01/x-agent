//! 从已经生效的插件装配计划投影 Worker 的服务依赖。

use codeagent_plugin_extension_management::PluginLoad;
use serde::Serialize;

#[cfg(test)]
#[path = "../../../tests/unit/service/worker_health/dependencies/tests.rs"]
mod tests;

#[derive(Clone, Copy, Serialize)]
pub(in crate::service) struct PluginDependencies {
    state: DependencyState,
    bound_services: u32,
    missing_optional_services: u32,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum DependencyState {
    Satisfied,
    Degraded,
}

impl From<&PluginLoad> for PluginDependencies {
    fn from(plan: &PluginLoad) -> Self {
        Self::from_counts(
            plan.bindings.len(),
            plan.unavailable_optional_services.len(),
        )
    }
}

impl PluginDependencies {
    pub(in crate::service) fn from_counts(bound: usize, missing_optional: usize) -> Self {
        Self {
            state: if missing_optional > 0 {
                DependencyState::Degraded
            } else {
                DependencyState::Satisfied
            },
            bound_services: u32::try_from(bound).unwrap_or(u32::MAX),
            missing_optional_services: u32::try_from(missing_optional).unwrap_or(u32::MAX),
        }
    }

    pub(in crate::service) fn is_degraded(self) -> bool {
        matches!(self.state, DependencyState::Degraded)
    }
}

#[derive(Clone, Copy)]
pub(in crate::service) enum WorkerDependencyRole {
    Control,
    TextTool,
    ModelProvider,
    MemoryRanker,
    ArtifactExecutor,
}

impl WorkerDependencyRole {
    fn label(self) -> &'static str {
        match self {
            Self::Control => "control",
            Self::TextTool => "text_tool",
            Self::ModelProvider => "model_provider",
            Self::MemoryRanker => "memory_ranker",
            Self::ArtifactExecutor => "artifact_executor",
        }
    }
}

pub(in crate::service) struct OptionalDependencyDiagnostic {
    role: WorkerDependencyRole,
    unavailable_provider_count: u32,
    incompatible_version_count: u32,
}

impl OptionalDependencyDiagnostic {
    pub(in crate::service) fn from_load(
        plan: &PluginLoad,
        role: WorkerDependencyRole,
    ) -> Option<Self> {
        let gaps = &plan.unavailable_optional_services;
        if gaps.is_empty() {
            return None;
        }
        let unavailable = gaps
            .iter()
            .filter(|gap| gap.available_versions.is_empty())
            .count();
        Some(Self {
            role,
            unavailable_provider_count: u32::try_from(unavailable).unwrap_or(u32::MAX),
            incompatible_version_count: u32::try_from(gaps.len() - unavailable).unwrap_or(u32::MAX),
        })
    }

    pub(in crate::service) fn record(self) {
        // 服务键和版本范围是签名清单中的字符串。日志仅记录类型、计数和宿主选择的角色。
        // 清单 v1 无依赖到功能的映射，诊断限定为可选功能范围。
        tracing::warn!(
            target: crate::observability::LOCAL_WORKER_DEPENDENCY_TARGET,
            parent: None,
            role = self.role.label(),
            missing_optional_services = self
                .unavailable_provider_count
                .saturating_add(self.incompatible_version_count),
            unavailable_provider_count = self.unavailable_provider_count,
            incompatible_version_count = self.incompatible_version_count,
            affected_functions = "optional_features_unmapped",
            recovery_condition = "compatible_host_binding_then_reassemble",
            "worker_optional_dependencies_degraded"
        );
    }
}
