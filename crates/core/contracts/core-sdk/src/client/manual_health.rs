//! 显式健康检查与被动状态读取分开。报告只包含已登记本机组件。

use super::Client;
use crate::{
    ClientError, WorkerDependencies, WorkerDependencyState, WorkerFault, WorkerResources,
    wire::present,
};
use http::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{collections::BTreeSet, time::Duration};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthCheckStatus {
    Healthy,
    Degraded,
    Unavailable,
    TimedOut,
    NotSelected,
    NotChecked,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthCheckSource {
    Probe,
    Observation,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct PluginHealthCheck {
    pub plugin_id: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub version: Option<String>,
    pub source: HealthCheckSource,
    pub status: HealthCheckStatus,
    /// 探测失败时，宿主仍可能取得同一就绪进程的独立读数。
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub resources: Option<WorkerResources>,
    /// 同一选版的依赖装配观测，可独立于本次健康探测结果取得。
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub dependencies: Option<WorkerDependencies>,
    /// 关联 `version` 的最近一次结构化故障。
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub last_fault: Option<WorkerFault>,
}

impl PluginHealthCheck {
    fn validates_worker_observation(&self) -> bool {
        if self.resources.is_none() && self.last_fault.is_none() && self.dependencies.is_none() {
            return true;
        }
        self.version.is_some()
            && !matches!(
                self.status,
                HealthCheckStatus::NotSelected | HealthCheckStatus::NotChecked
            )
            && self.resources.is_none_or(WorkerResources::has_measurement)
            && self.last_fault.is_none_or(WorkerFault::matches_origin)
            && self.dependencies.is_none_or(|dependencies| {
                dependencies.matches_counts()
                    && (self.status != HealthCheckStatus::Healthy
                        || dependencies.state == WorkerDependencyState::Satisfied)
            })
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ManualHealthReport {
    pub process: HealthCheckStatus,
    pub cordis: HealthCheckStatus,
    pub sqlite: HealthCheckStatus,
    pub external_dependencies: HealthCheckStatus,
    /// 当前配置的本机模型探测结果。旧服务或未配置模型时省略。
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub model_dependency: Option<HealthCheckStatus>,
    pub plugins: Vec<PluginHealthCheck>,
    pub plugins_truncated: bool,
}

impl Client {
    /// 经当前本机凭据检查已登记组件，调用方无需传入任何目标地址。
    pub async fn check_health(&self) -> Result<ManualHealthReport, ClientError> {
        let report: ManualHealthReport = self
            .transport
            .json_with_status(
                Method::POST,
                "/api/v1/status/health-check",
                Some(json!({})),
                Duration::from_secs(12),
                Some(StatusCode::OK),
            )
            .await?;
        let mut seen = BTreeSet::new();
        if report.process != HealthCheckStatus::Healthy
            || report.external_dependencies != HealthCheckStatus::NotChecked
            || !matches!(
                report.model_dependency,
                None | Some(
                    HealthCheckStatus::Healthy
                        | HealthCheckStatus::Unavailable
                        | HealthCheckStatus::TimedOut
                )
            )
            || report.plugins.len() > 32
            || report.plugins.iter().any(|item| {
                !valid_label(&item.plugin_id)
                    || !seen.insert(item.plugin_id.as_str())
                    || item
                        .version
                        .as_deref()
                        .is_some_and(|version| !valid_label(version))
                    || !item.validates_worker_observation()
            })
        {
            return Err(ClientError::Protocol("invalid manual health report"));
        }
        Ok(report)
    }
}

fn valid_label(value: &str) -> bool {
    value.len() <= 256 && !value.trim().is_empty() && !value.chars().any(char::is_control)
}
