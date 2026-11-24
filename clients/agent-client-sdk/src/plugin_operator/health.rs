//! 插件只读接口的宿主健康快照。固定进程的观测能力与生命周期操作分离。

use crate::{WorkerDependencies, WorkerFault, WorkerResources, wire::present};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct WorkerHealth {
    pub managed: bool,
    pub connection: WorkerConnection,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub window: Option<WorkerHealthWindow>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub resources: Option<WorkerResources>,
    /// 当前就绪实例在宿主装配时核实的服务绑定。
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub dependencies: Option<WorkerDependencies>,
    /// 当前选版连接不可用时仍可报告此前观测到的故障。
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub last_fault: Option<WorkerFault>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerConnection {
    Ready,
    Unavailable,
    NotSelected,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct WorkerHealthWindow {
    pub state: WorkerHealthState,
    pub breaker: WorkerBreaker,
    pub window_seconds: u64,
    pub samples: u64,
    /// 100 个基点等于 1%。
    pub error_rate_basis_points: u16,
    pub p95_latency_ms: u64,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub baseline_latency_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerHealthState {
    Healthy,
    Degraded,
    Unhealthy,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerBreaker {
    Closed,
    Open,
    HalfOpen,
}

impl WorkerHealth {
    pub(super) fn validates(&self, selected: bool, previous: bool, revision: u64) -> bool {
        if !self.managed && (!selected || previous || revision != 0) {
            return false;
        }
        let reports_selection = self.connection != WorkerConnection::NotSelected;
        if reports_selection != selected {
            return false;
        }
        let invalid_resources = self.resources.is_some_and(|resources| {
            self.connection != WorkerConnection::Ready || !resources.has_measurement()
        });
        let invalid_dependencies = self.dependencies.is_some_and(|dependencies| {
            self.connection != WorkerConnection::Ready || !dependencies.matches_counts()
        });
        if invalid_resources || invalid_dependencies {
            return false;
        }
        if self
            .last_fault
            .is_some_and(|fault| !selected || !fault.matches_origin())
        {
            return false;
        }
        self.window.as_ref().is_none_or(|window| {
            self.connection == WorkerConnection::Ready
                && window.window_seconds != 0
                && window.error_rate_basis_points <= 10_000
                && matches!(
                    (window.breaker, window.state),
                    (WorkerBreaker::Closed, WorkerHealthState::Healthy)
                        | (WorkerBreaker::Open, WorkerHealthState::Unhealthy)
                        | (
                            WorkerBreaker::HalfOpen,
                            WorkerHealthState::Unhealthy | WorkerHealthState::Degraded
                        )
                )
        })
    }
}
