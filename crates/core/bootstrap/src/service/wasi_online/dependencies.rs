//! 仅记录宿主已装配选版的可选服务缺口。

use super::WasiSnapshot;
use crate::observability::LOCAL_WASI_DEPENDENCY_TARGET;

impl WasiSnapshot {
    pub(super) fn record_optional_dependency_diagnostic(&self) {
        if self.missing_optional_services == 0 {
            return;
        }
        let role = if self.memory.is_some() {
            "memory_ranker"
        } else {
            "text_tool"
        };
        let missing = u32::try_from(self.missing_optional_services).unwrap_or(u32::MAX);
        // 当前宿主未开放业务服务，缺口均为无提供方。清单 v1 未声明功能映射。
        tracing::warn!(
            target: LOCAL_WASI_DEPENDENCY_TARGET,
            parent: None,
            role,
            missing_optional_services = missing,
            unavailable_provider_count = missing,
            incompatible_version_count = 0,
            affected_functions = "optional_features_unmapped",
            recovery_condition = "compatible_host_binding_then_reassemble",
            "wasi_optional_dependencies_degraded"
        );
    }
}
