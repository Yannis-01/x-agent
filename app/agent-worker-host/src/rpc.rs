//! Worker 每连接一个本机会话。传输层验证身份，控制器管理租约和排空。

#![allow(clippy::result_large_err)] // Tonic 的 RPC 错误类型。

mod calls;
mod health;
mod observation;
mod readiness;
mod transport;

pub use health::WorkerHealthPolicy;
pub use observation::WorkerHostObservation;
pub use readiness::{WorkerCandidateProfile, WorkerReadiness};
pub use transport::LocalWorkerIo;

use crate::WorkerFaultObservation;
use crate::native_plugin::WorkerHostGeneration;
use crate::{HostController, HostError, HostState, InterruptedInvocation, ResourceLimits};
use agent_worker_protocol::worker::{self as wire, worker_server::Worker};
use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    pin::Pin,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::{Notify, watch};
use tokio_stream::Stream;
use tonic::{Request, Response, Status};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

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

pub struct LocalWorkerHost {
    rpc: WorkerRpc,
    startup_probe: Option<readiness::StartupProbe>,
    candidate_observer_taken: bool,
    generation: Option<Arc<WorkerHostGeneration>>,
}

impl LocalWorkerHost {
    pub fn new(
        config: WorkerRpcConfig,
        worker: impl ReadOnlyWorker,
        report_interruption: impl Fn(InterruptedInvocation) + Send + Sync + 'static,
    ) -> Result<Self, Status> {
        Self::with_health_policy(
            config,
            worker,
            report_interruption,
            WorkerHealthPolicy::default(),
        )
    }

    /// 使用启动器提供的健康策略与该插件版本的延迟基线。
    pub fn with_health_policy(
        config: WorkerRpcConfig,
        worker: impl ReadOnlyWorker,
        report_interruption: impl Fn(InterruptedInvocation) + Send + Sync + 'static,
        health_policy: WorkerHealthPolicy,
    ) -> Result<Self, Status> {
        Self::build(config, worker, report_interruption, health_policy, None)
    }

    fn build(
        mut config: WorkerRpcConfig,
        worker: impl ReadOnlyWorker,
        report_interruption: impl Fn(InterruptedInvocation) + Send + Sync + 'static,
        health_policy: WorkerHealthPolicy,
        startup_probe: Option<readiness::StartupProbe>,
    ) -> Result<Self, Status> {
        let probe_timeout = startup_probe
            .as_ref()
            .map_or(readiness::MAX_PROBE_TIMEOUT, |probe| probe.timeout);
        let health = health::WorkerHealth::new(health_policy, probe_timeout)?;
        if config.launch_nonce.is_empty()
            || [
                &config.plugin_id,
                &config.plugin_version,
                &config.host_api_range,
                &config.protocol_version,
                &config.capability_digest,
            ]
            .into_iter()
            .chain(&config.capabilities)
            .any(|value| value.trim().is_empty())
            || config.limits.max_concurrency == 0
            || config.limits.max_deadline_ms == 0
        {
            return Err(Status::invalid_argument(
                "incomplete verified worker configuration",
            ));
        }
        let nonce = hex::encode(std::mem::take(&mut config.launch_nonce));
        let host = HostController::new(
            nonce,
            config.protocol_version.clone(),
            config.capabilities.clone(),
            config.limits,
        );
        Ok(Self {
            rpc: WorkerRpc(Arc::new(Inner {
                requires_startup_probe: startup_probe.is_some(),
                readiness: watch::Sender::new(WorkerReadiness::WaitingForHandshake),
                config,
                state: Mutex::new(State {
                    authorized: false,
                    handshake_deadline: None,
                    host,
                    health,
                    calls: BTreeMap::new(),
                    used_cancel_tokens: BTreeSet::new(),
                }),
                handshaken: Arc::new(AtomicBool::new(false)),
                worker: Box::new(worker),
                report_interruption: Box::new(report_interruption),
                deadline_changed: Notify::new(),
                stopping: Notify::new(),
                process_health: Notify::new(),
                faults: WorkerFaultObservation::default(),
            })),
            startup_probe,
            candidate_observer_taken: false,
            generation: None,
        })
    }

    pub(crate) fn with_generation(mut self, generation: Arc<WorkerHostGeneration>) -> Self {
        self.generation = Some(generation);
        self
    }

    /// 运行一条本机连接，断开后撤销会话并把仍活动的调用交给监督器。
    pub async fn serve(
        self,
        io: LocalWorkerIo,
        stop: impl Future<Output = ()> + Send,
    ) -> Result<(), tonic::transport::Error> {
        let generation = self.generation;
        let _lease = match &generation {
            Some(generation) => match generation.enter() {
                Some(lease) => Some(lease),
                None => return Ok(()),
            },
            None => None,
        };
        let stop = async {
            match &generation {
                Some(generation) => {
                    tokio::select! {
                        _ = stop => {},
                        _ = generation.cancelled() => {},
                    }
                }
                None => stop.await,
            }
        };
        transport::serve(self.rpc, io, stop, HANDSHAKE_TIMEOUT, self.startup_probe).await
    }
}

#[derive(Clone)]
struct WorkerRpc(Arc<Inner>);

struct Inner {
    config: WorkerRpcConfig,
    requires_startup_probe: bool,
    readiness: watch::Sender<WorkerReadiness>,
    state: Mutex<State>,
    handshaken: Arc<AtomicBool>,
    worker: Box<dyn ReadOnlyWorker>,
    report_interruption: Box<dyn Fn(InterruptedInvocation) + Send + Sync>,
    deadline_changed: Notify,
    stopping: Notify,
    process_health: Notify,
    faults: WorkerFaultObservation,
}

struct State {
    authorized: bool,
    handshake_deadline: Option<tokio::time::Instant>,
    host: HostController,
    health: health::WorkerHealth,
    calls: BTreeMap<String, calls::ActiveCall>,
    used_cancel_tokens: BTreeSet<[u8; 32]>,
}

impl WorkerRpc {
    fn state(&self) -> Result<MutexGuard<'_, State>, Status> {
        self.0
            .state
            .lock()
            .map_err(|_| Status::internal("worker state is unavailable"))
    }

    fn authorized_state(&self) -> Result<MutexGuard<'_, State>, Status> {
        let state = self.state()?;
        if state.authorized {
            Ok(state)
        } else {
            Err(Status::unauthenticated("worker handshake required"))
        }
    }

    fn report(&self, interruptions: Vec<InterruptedInvocation>) {
        for interruption in interruptions {
            (self.0.report_interruption)(interruption);
        }
    }
}

type ChunkStream = Pin<Box<dyn Stream<Item = Result<wire::InvokeChunk, Status>> + Send>>;

#[tonic::async_trait]
impl Worker for WorkerRpc {
    type InvokeStreamStream = ChunkStream;

    async fn handshake(
        &self,
        request: Request<wire::HandshakeRequest>,
    ) -> Result<Response<wire::HandshakeResponse>, Status> {
        let request = request.into_inner();
        let expected = &self.0.config;
        if request.plugin_id != expected.plugin_id
            || request.plugin_version != expected.plugin_version
            || request.runtime_kind != "worker"
            || request.host_api_range != expected.host_api_range
            || request.capability_digest != expected.capability_digest
        {
            return Err(Status::unauthenticated(
                "worker identity does not match launch",
            ));
        }
        let mut state = self.state()?;
        if state
            .handshake_deadline
            .is_some_and(|deadline| tokio::time::Instant::now() >= deadline)
        {
            return Err(Status::deadline_exceeded(
                "worker handshake deadline elapsed",
            ));
        }
        let response = state
            .host
            .handshake(crate::HandshakeRequest {
                request_id: request
                    .request_id
                    .clone()
                    .unwrap_or_else(|| "handshake".into()),
                launch_nonce: hex::encode(&request.launch_nonce),
                plugin_id: request.plugin_id,
                plugin_version: request.plugin_version,
                host_api_range: request.host_api_range,
                protocol_version: request.protocol_version,
                capability_digest: request.capability_digest,
            })
            .map_err(status_for)?;
        state.authorized = true;
        self.0
            .readiness
            .send_replace(if self.0.requires_startup_probe {
                WorkerReadiness::Probing
            } else {
                WorkerReadiness::Ready
            });
        self.0.handshaken.store(true, Ordering::Release);
        Ok(Response::new(wire::HandshakeResponse {
            accepted: response.accepted,
            protocol_version: response.host_protocol_version,
            capabilities: response.capabilities,
            launch_nonce: request.launch_nonce,
            request_id: request.request_id,
            ..Default::default()
        }))
    }

    async fn capabilities(
        &self,
        request: Request<wire::CapabilitiesRequest>,
    ) -> Result<Response<wire::CapabilitiesResponse>, Status> {
        let _state = self.authorized_state()?;
        let request_id = request.into_inner().request_id;
        required(&[&request_id])?;
        Ok(Response::new(wire::CapabilitiesResponse {
            request_id,
            capabilities: self.0.config.capabilities.clone(),
            capability_digest: self.0.config.capability_digest.clone(),
        }))
    }

    async fn invoke(
        &self,
        request: Request<wire::InvokeRequest>,
    ) -> Result<Response<wire::InvokeResponse>, Status> {
        self.invoke_read(request.into_inner())
            .await
            .map(Response::new)
    }

    async fn invoke_stream(
        &self,
        _: Request<wire::InvokeRequest>,
    ) -> Result<Response<Self::InvokeStreamStream>, Status> {
        let _state = self.authorized_state()?;
        Err(Status::unimplemented(
            "worker streaming adapter is not configured",
        ))
    }

    async fn cancel(
        &self,
        request: Request<wire::CancelRequest>,
    ) -> Result<Response<wire::CancelResponse>, Status> {
        self.cancel_read(request.into_inner()).map(Response::new)
    }

    async fn health(
        &self,
        request: Request<wire::HealthRequest>,
    ) -> Result<Response<wire::HealthReport>, Status> {
        let mut state = self.authorized_state()?;
        let request_id = request.into_inner().request_id;
        required(&[&request_id])?;
        let health = state.host.health();
        let host_status = match *self.0.readiness.borrow() {
            WorkerReadiness::Probing => {
                self.0.process_health.notify_one();
                crate::HealthStatus::Starting
            }
            WorkerReadiness::ProbeFailed | WorkerReadiness::ProbeTimedOut => {
                crate::HealthStatus::Unhealthy
            }
            _ => health.status,
        };
        let (status, error_rate, p95_latency_ms) = state.health.report(Instant::now(), host_status);
        Ok(Response::new(wire::HealthReport {
            status: match status {
                crate::HealthStatus::Starting => "starting",
                crate::HealthStatus::Healthy => "healthy",
                crate::HealthStatus::Degraded => "degraded",
                crate::HealthStatus::Unhealthy => "unhealthy",
                crate::HealthStatus::Draining => "draining",
                crate::HealthStatus::Stopped => "stopped",
            }
            .into(),
            protocol_version: self.0.config.protocol_version.clone(),
            capabilities: self.0.config.capabilities.clone(),
            concurrency: bounded_u32(self.0.config.limits.max_concurrency),
            error_rate,
            p95_latency_ms,
            resource_usage: Some(wire::ResourceUsage {
                active_calls: bounded_u32(health.active_invocations),
                // CPU、内存和磁盘计量由进程监督器提供。此桥接仅有活动租约计数。
                ..Default::default()
            }),
            request_id: Some(request_id),
        }))
    }

    async fn migrate_state(
        &self,
        _: Request<wire::StateMigrationRequest>,
    ) -> Result<Response<wire::StateMigrationResponse>, Status> {
        let _state = self.authorized_state()?;
        Err(Status::unimplemented(
            "worker state migration adapter is not configured",
        ))
    }

    async fn restore_state(
        &self,
        _: Request<wire::StateRestoreRequest>,
    ) -> Result<Response<wire::StateRestoreResponse>, Status> {
        let _state = self.authorized_state()?;
        Err(Status::permission_denied(
            "only the host can restore a Worker state snapshot",
        ))
    }

    async fn invoke_stateful_text(
        &self,
        _: Request<wire::StatefulTextRequest>,
    ) -> Result<Response<wire::StatefulTextResponse>, Status> {
        let _state = self.authorized_state()?;
        Err(Status::permission_denied(
            "only the host can supply a private state snapshot",
        ))
    }

    async fn shutdown(
        &self,
        request: Request<wire::ShutdownRequest>,
    ) -> Result<Response<wire::ShutdownResponse>, Status> {
        let request = request.into_inner();
        let mut state = self.authorized_state()?;
        required(&[&request.request_id, &request.reason])?;
        let deadline_ms = request
            .deadline_unix_ms
            .map(remaining_ms)
            .transpose()?
            .unwrap_or(60_000);
        let report = state
            .host
            .shutdown(crate::ShutdownRequest {
                request_id: request.request_id.clone(),
                deadline_ms,
                force: request.force.unwrap_or(false),
            })
            .map_err(status_for)?;
        state.interrupt_calls(&report.interrupted, Instant::now());
        self.0
            .readiness
            .send_replace(if report.state == HostState::Stopped {
                WorkerReadiness::Closed
            } else {
                WorkerReadiness::Draining
            });
        drop(state);
        self.report(report.interrupted);
        self.state_changed(report.state);
        Ok(Response::new(wire::ShutdownResponse {
            request_id: request.request_id,
            status: if report.state == HostState::Stopped {
                "stopped"
            } else {
                "draining"
            }
            .into(),
            ..Default::default()
        }))
    }
}

fn bounded_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

fn required(fields: &[&str]) -> Result<(), Status> {
    if fields.iter().any(|value| value.trim().is_empty()) {
        Err(Status::invalid_argument(
            "required worker request field is empty",
        ))
    } else {
        Ok(())
    }
}

fn remaining_ms(deadline_unix_ms: i64) -> Result<u64, Status> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Status::unavailable("worker clock is unavailable"))?;
    let deadline = u64::try_from(deadline_unix_ms)
        .map(Duration::from_millis)
        .map_err(|_| Status::invalid_argument("invalid worker deadline"))?;
    let remaining = deadline
        .checked_sub(now)
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
        .filter(|value| *value > 0)
        .ok_or_else(|| Status::deadline_exceeded("worker deadline elapsed"))?;
    Ok(remaining)
}

fn status_for(error: HostError) -> Status {
    match error {
        HostError::InvalidHandshake | HostError::InvalidHandshakeField(_) => {
            Status::unauthenticated("invalid worker handshake")
        }
        HostError::InvalidState(_) => Status::failed_precondition("worker is not ready"),
        HostError::DeadlineExceeded | HostError::DeadlineExpired => {
            Status::deadline_exceeded("worker deadline exceeded")
        }
        HostError::ConcurrencyExhausted => {
            Status::resource_exhausted("worker concurrency exhausted")
        }
        HostError::InvocationNotFound(_) => Status::not_found("worker invocation not found"),
        HostError::InvocationConflict => Status::already_exists("conflicting worker invocation"),
        HostError::InvalidInvocationField(_)
        | HostError::InvalidCancelField(_)
        | HostError::InvalidShutdownField
        | HostError::InvalidShutdownDeadline => Status::invalid_argument("invalid worker request"),
    }
}

#[cfg(test)]
#[path = "../tests/unit/rpc/tests.rs"]
mod tests;
