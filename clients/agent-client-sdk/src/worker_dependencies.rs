//! 宿主组装 Worker 依赖时记录的聚合计数，不包含具体服务标识。

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerDependencies {
    pub state: WorkerDependencyState,
    /// 当前实例已绑定的服务数。
    pub bound_services: u32,
    /// 当前实例未绑定且不影响其装配的可选服务数。
    pub missing_optional_services: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerDependencyState {
    Satisfied,
    Degraded,
}

impl WorkerDependencies {
    pub(crate) fn matches_counts(self) -> bool {
        (self.state == WorkerDependencyState::Satisfied) == (self.missing_optional_services == 0)
    }
}
