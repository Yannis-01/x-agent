//! 启动、观察、RPC 调用及恢复的数据契约。
use crate::worker_host::ResourceLimits;
use configuration_and_feature_flags_contracts::ConfigSnapshot;
use core_contracts::runtime_health::{LatencyBaseline, RuntimeHealthPolicy};
use external_wire::worker as wire;
use std::time::Duration;
use thiserror::Error;
/// 启动器从已验证的 Manifest 和 Policy 提供连接身份与允许的只读能力。
#[derive(Clone)]
pub struct WorkerRpcConfig {
    pub launch_nonce: Vec<u8>,
    pub plugin_id: String,
    pub plugin_version: String,
    pub host_api_range: String,
    pub protocol_version: String,
    pub capability_digest: String,
    pub capabilities: Vec<String>,
    pub limits: ResourceLimits,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WorkerReadError;

/// 此阶段接入由宿主注入的纯读取实现，宿主应用负责提供数据和约束。
#[tonic::async_trait]
pub trait ReadOnlyWorker: Send + Sync + 'static {
    async fn invoke(&self, capability: &str, input: Vec<u8>) -> Result<Vec<u8>, WorkerReadError>;
}

/// 监督器在 Ready 后才可注册这个 Worker 的能力。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkerReadiness {
    WaitingForHandshake,
    Probing,
    Ready,
    HandshakeTimedOut,
    ProbeFailed,
    ProbeTimedOut,
    Draining,
    Closed,
}

/// 与实际握手、调用白名单及租约上限关联的只读视图。
pub struct WorkerCandidateProfile<'a> {
    pub plugin_id: &'a str,
    pub plugin_version: &'a str,
    pub host_api_range: &'a str,
    pub protocol_version: &'a str,
    pub capability_digest: &'a str,
    pub capabilities: &'a [String],
    pub limits: ResourceLimits,
}

#[derive(Clone, Copy, Debug, Error, Eq, PartialEq)]
pub enum RemoteError {
    #[error("the worker does not implement the permitted capability")]
    PermissionDenied,
    #[error("the worker returned an invalid reply")]
    InvalidReply,
    #[error("the worker is unavailable")]
    Unavailable,
    #[error("the worker invocation was cancelled")]
    Cancelled,
    #[error("the worker invocation exceeded its deadline")]
    Timeout,
    #[error("the worker invocation exceeded a resource limit")]
    ResourceExhausted,
}

pub struct MeasuredText {
    pub text: String,
    pub usage: wire::Usage,
}

pub struct WorkerStateSnapshot {
    pub revision: u64,
    pub state_digest: String,
    pub state: Vec<u8>,
}

pub struct StatefulTextSnapshot<'a> {
    pub activation_revision: u64,
    pub state_revision: u64,
    pub state_digest: &'a str,
    pub json: &'a [u8],
}

pub struct StatefulTextReply {
    pub text: String,
    pub proposal: Option<Vec<u8>>,
}

#[derive(Clone, Copy)]
pub struct WorkerStateMigration<'a> {
    pub request_id: &'a str,
    pub from_version: &'a str,
    pub source_package_digest: &'a str,
    pub source_schema_digest: &'a str,
    pub state_digest: &'a str,
    pub state: &'a [u8],
}

/// 通过 RPC 核验的候选数据。业务层仍须验证目标 Schema 和发布事务。
#[derive(Debug, PartialEq, Eq)]
pub struct MigratedWorkerState {
    pub state: Vec<u8>,
    pub state_digest: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkerProbeState {
    Healthy,
    Degraded,
    Unavailable,
}

#[derive(Clone, Copy)]
pub struct RemoteHealthConfig {
    pub policy: RuntimeHealthPolicy,
    pub probe_timeout: Duration,
}

impl RemoteHealthConfig {
    /// 从启动器已发布的配置固定本实例策略。未提供基线时仅用成功业务调用学习。
    pub fn from_published_profile(profile: &ConfigSnapshot, baseline: Option<Duration>) -> Self {
        let runtime = &profile.profile.runtime;
        let health = &runtime.plugin_health;
        Self {
            policy: RuntimeHealthPolicy {
                window: Duration::from_secs(health.window_seconds),
                error_rate_percent: health.error_rate_percent,
                p95_baseline_multiplier: health.p95_baseline_multiplier,
                cooldown: Duration::from_secs(health.cooldown_seconds),
                latency_baseline: baseline.map_or(LatencyBaseline::Learn, LatencyBaseline::Fixed),
            },
            probe_timeout: Duration::from_secs(runtime.health_probe_deadline_seconds),
        }
    }
}
