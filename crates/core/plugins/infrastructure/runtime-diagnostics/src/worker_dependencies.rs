//! Worker dependency diagnostic policy over host assembly observations.

use serde::Serialize;

pub const LOCAL_WORKER_DEPENDENCY_TARGET: &str = "codeagent_worker_dependencies";

#[cfg(test)]
#[path = "../tests/unit/worker_dependencies.rs"]
mod tests;

#[derive(Clone, Copy, Serialize)]
pub struct PluginDependencies {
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

impl PluginDependencies {
    pub fn from_counts(bound: usize, missing_optional: usize) -> Self {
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

    pub fn is_degraded(self) -> bool {
        matches!(self.state, DependencyState::Degraded)
    }
}

#[derive(Clone, Copy)]
pub enum WorkerDependencyRole {
    Control,
    TextTool,
    ModelProvider,
    ArtifactExecutor,
}

impl WorkerDependencyRole {
    fn label(self) -> &'static str {
        match self {
            Self::Control => "control",
            Self::TextTool => "text_tool",
            Self::ModelProvider => "model_provider",
            Self::ArtifactExecutor => "artifact_executor",
        }
    }
}

pub struct OptionalDependencyDiagnostic {
    role: WorkerDependencyRole,
    unavailable_provider_count: u32,
    incompatible_version_count: u32,
}

impl OptionalDependencyDiagnostic {
    /// Each observation represents a gap and indicates whether any provider versions exist.
    pub fn from_provider_availability(
        role: WorkerDependencyRole,
        has_provider_versions: impl IntoIterator<Item = bool>,
    ) -> Option<Self> {
        let mut unavailable_provider_count = 0u32;
        let mut incompatible_version_count = 0u32;
        for available in has_provider_versions {
            let count = if available {
                &mut incompatible_version_count
            } else {
                &mut unavailable_provider_count
            };
            *count = count.saturating_add(1);
        }
        (unavailable_provider_count != 0 || incompatible_version_count != 0).then_some(Self {
            role,
            unavailable_provider_count,
            incompatible_version_count,
        })
    }

    pub fn record(self) {
        // 服务键和版本范围是签名清单中的字符串。日志仅记录类型、计数和宿主选择的角色。
        // 清单 v1 无依赖到功能的映射，诊断限定为可选功能范围。
        agent_telemetry::event!(Warn, "worker_optional_dependencies_degraded");
        tracing::warn!(
            target: LOCAL_WORKER_DEPENDENCY_TARGET,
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
