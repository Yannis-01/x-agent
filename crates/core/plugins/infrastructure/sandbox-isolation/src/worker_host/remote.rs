//! 宿主通过已核对进程身份的第二条 IPC 发起只读 Worker 调用。

mod health;
pub use health::{RemoteHealthConfig, WorkerProbeState};
mod measured;
pub use measured::MeasuredText;
mod migration;
pub use migration::{MigratedWorkerState, WorkerStateMigration};
mod restore;
pub use restore::WorkerStateSnapshot;
mod stateful_text;
pub use stateful_text::{StatefulTextReply, StatefulTextSnapshot};

use crate::worker_host::rpc::{LocalWorkerIo, WorkerRpcConfig};
use crate::worker_host::{WorkerFault, WorkerFaultCode, WorkerFaultObservation};
use external_wire::worker::{self as wire, worker_client::WorkerClient};
use hyper_util::rt::TokioIo;
use std::{
    future::Future,
    io,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore, TryAcquireError, watch},
    task::JoinHandle,
    time::{Instant, sleep_until, timeout},
};
use tonic::{
    Code, Request, Status,
    transport::{Channel, Endpoint},
};
use tower::service_fn;

mod streaming;

const MAX_TEXT_BYTES: usize = 64 * 1024;
const FRAME_OVERHEAD: usize = 4096;
const MAX_FRAME_BYTES: usize = MAX_TEXT_BYTES + FRAME_OVERHEAD;
pub use core_runtime_services::worker_host::{MAX_MODEL_FRAME_BYTES, MAX_MODEL_INPUT_BYTES};
const STARTUP_REQUEST: &str = "codeagent-host-startup";
const HEALTH_REQUEST: &str = "codeagent-host-health";
pub(crate) const CANCEL_LIMIT: Duration = Duration::from_millis(200);

#[derive(Clone)]
pub struct ReadOnlyRemote {
    client: WorkerClient<Channel>,
    generation: Option<Arc<crate::worker_host::plugin::WorkerHostGeneration>>,
    capability: Option<String>,
    stateful_only: bool,
    plugin_id: String,
    plugin_version: String,
    protocol_version: String,
    capabilities: Vec<String>,
    migration: Option<Arc<migration::MigrationBinding>>,
    state: Arc<RemoteState>,
    faults: WorkerFaultObservation,
    max_duration: Duration,
    max_input_bytes: usize,
}

pub use core_runtime_services::worker_host::RemoteError;

enum PeerResult<T> {
    Terminal(Result<T, RemoteError>),
    Declined(RemoteError),
    TransportFailure(RemoteError),
    NeedsCancellation(RemoteError),
    RejectPeer(RemoteError),
}

impl ReadOnlyRemote {
    /// IPC 由启动器认证。应用握手再次核对 nonce、协议和唯一许可能力，拒绝连接重建。
    pub async fn connect(
        io: LocalWorkerIo,
        config: &WorkerRpcConfig,
        deadline: Duration,
    ) -> Result<Self, RemoteError> {
        Self::connect_bounded(io, config, deadline, MAX_TEXT_BYTES, true, None, true).await
    }

    /// Provider 的统一 JSON 上下文独享较大的发送预算，响应解码仍使用原上限。
    pub async fn connect_model(
        io: LocalWorkerIo,
        config: &WorkerRpcConfig,
        deadline: Duration,
    ) -> Result<Self, RemoteError> {
        Self::connect_bounded(
            io,
            config,
            deadline,
            MAX_MODEL_INPUT_BYTES,
            true,
            None,
            true,
        )
        .await
    }

    /// 仅供声明迁移的控制型候选，使用已认证连接但不开放业务 Invoke。
    pub async fn connect_for_migration(
        io: LocalWorkerIo,
        config: &WorkerRpcConfig,
        deadline: Duration,
    ) -> Result<Self, RemoteError> {
        Self::connect_bounded(io, config, deadline, MAX_TEXT_BYTES, false, None, true).await
    }

    /// 有状态 Worker 可以在完成快照恢复前报告 Starting。此连接只用于状态准备。
    pub async fn connect_for_pending_state(
        io: LocalWorkerIo,
        config: &WorkerRpcConfig,
        deadline: Duration,
    ) -> Result<Self, RemoteError> {
        Self::connect_bounded(io, config, deadline, MAX_TEXT_BYTES, false, None, false).await
    }

    /// 为一个已隔离进程建立独立的业务健康窗口，并将其交给进程监督器。
    pub async fn connect_monitored(
        io: LocalWorkerIo,
        config: &WorkerRpcConfig,
        deadline: Duration,
        health: RemoteHealthConfig,
        model_input: bool,
    ) -> Result<Self, RemoteError> {
        let max_input_bytes = if model_input {
            MAX_MODEL_INPUT_BYTES
        } else {
            MAX_TEXT_BYTES
        };
        let health = health::RemoteHealth::new(health, config)?;
        Self::connect_bounded(
            io,
            config,
            deadline,
            max_input_bytes,
            true,
            Some(health),
            true,
        )
        .await
    }

    /// 只开放带完整快照的文本调用，先完成状态恢复，再由监督器公布就绪。
    pub async fn connect_stateful_text(
        io: LocalWorkerIo,
        config: &WorkerRpcConfig,
        deadline: Duration,
        health: RemoteHealthConfig,
    ) -> Result<Self, RemoteError> {
        let health = health::RemoteHealth::new(health, config)?;
        let mut remote = Self::connect_bounded(
            io,
            config,
            deadline,
            MAX_TEXT_BYTES,
            true,
            Some(health),
            false,
        )
        .await?;
        remote.stateful_only = true;
        Ok(remote)
    }

    async fn connect_bounded(
        io: LocalWorkerIo,
        config: &WorkerRpcConfig,
        deadline: Duration,
        max_input_bytes: usize,
        allow_invoke: bool,
        health_monitor: Option<health::RemoteHealth>,
        initial_probe: bool,
    ) -> Result<Self, RemoteError> {
        let capability = match (allow_invoke, config.capabilities.as_slice()) {
            (true, [capability]) => Some(capability.clone()),
            (true, _) => return Err(RemoteError::PermissionDenied),
            (false, _) => None,
        };
        if !(1..=Semaphore::MAX_PERMITS).contains(&config.limits.max_concurrency)
            || config.limits.max_deadline_ms == 0
        {
            return Err(RemoteError::ResourceExhausted);
        }
        let mut io = Some(io);
        let ready = async {
            let channel = Endpoint::from_static("http://codeagent-worker.invalid")
                .connect_with_connector(service_fn(move |_| {
                    let stream = io.take();
                    async {
                        stream.map(TokioIo::new).ok_or_else(|| {
                            io::Error::new(
                                io::ErrorKind::NotConnected,
                                "Worker IPC was already consumed",
                            )
                        })
                    }
                }))
                .await
                .map_err(|_| RemoteError::Unavailable)?;
            let mut client = WorkerClient::new(channel)
                .max_decoding_message_size(MAX_FRAME_BYTES)
                .max_encoding_message_size(max_input_bytes + FRAME_OVERHEAD);
            let response = client
                .handshake(wire::HandshakeRequest {
                    plugin_id: config.plugin_id.clone(),
                    plugin_version: config.plugin_version.clone(),
                    host_api_range: config.host_api_range.clone(),
                    runtime_kind: "worker".into(),
                    protocol_version: config.protocol_version.clone(),
                    capability_digest: config.capability_digest.clone(),
                    launch_nonce: config.launch_nonce.clone(),
                    request_id: Some(STARTUP_REQUEST.into()),
                })
                .await
                .map_err(status_category)?
                .into_inner();
            if !response.accepted
                || response.request_id.as_deref() != Some(STARTUP_REQUEST)
                || !response.error_code.is_empty()
                || response.protocol_version != config.protocol_version
                || response.launch_nonce != config.launch_nonce
                || response.capabilities != config.capabilities
            {
                return Err(RemoteError::InvalidReply);
            }
            if initial_probe {
                verify_worker_health(&mut client, &config.protocol_version, &config.capabilities)
                    .await?;
            }
            Ok(Self {
                client,
                generation: None,
                capability,
                stateful_only: false,
                plugin_id: config.plugin_id.clone(),
                plugin_version: config.plugin_version.clone(),
                protocol_version: config.protocol_version.clone(),
                capabilities: config.capabilities.clone(),
                migration: None,
                faults: WorkerFaultObservation::default(),
                state: Arc::new(RemoteState {
                    permits: Arc::new(Semaphore::new(config.limits.max_concurrency)),
                    capacity: config.limits.max_concurrency,
                    unavailable: watch::Sender::new(()),
                    health: health_monitor,
                    migration: std::sync::OnceLock::new(),
                }),
                max_duration: Duration::from_millis(config.limits.max_deadline_ms),
                max_input_bytes,
            })
        };
        timeout(deadline, ready)
            .await
            .map_err(|_| RemoteError::Timeout)?
    }

    pub(crate) fn with_generation(
        mut self,
        generation: Option<Arc<crate::worker_host::plugin::WorkerHostGeneration>>,
    ) -> Self {
        self.generation = generation;
        self
    }

    async fn cancelled(&self) {
        match &self.generation {
            Some(generation) => generation.cancelled().await,
            None => std::future::pending().await,
        }
    }

    async fn in_generation<T>(
        &self,
        operation: impl Future<Output = Result<T, RemoteError>>,
    ) -> Result<T, RemoteError> {
        let _lease = self
            .generation
            .as_ref()
            .map(|g| g.enter().ok_or(RemoteError::Unavailable))
            .transpose()?;
        tokio::select! {
            biased;
            _ = self.cancelled() => Err(RemoteError::Unavailable),
            result = operation => result,
        }
    }

    /// 原生宿主和出站 RPC 使用同一实例的故障观测。
    pub fn with_fault_observation(mut self, faults: WorkerFaultObservation) -> Self {
        self.faults = faults;
        self
    }

    pub fn last_fault(&self) -> Option<WorkerFault> {
        self.faults.latest()
    }

    /// 收到不可信的取消回执时，在释放调用租约前通知监督器撤下进程。
    pub async fn wait_until_unavailable(&self) {
        let mut changed = self.state.unavailable.subscribe();
        if !self.state.permits.is_closed() {
            tokio::select! {
                biased;
                () = self.cancelled() => self.state.disconnect(),
                _ = changed.changed() => {},
            }
        }
    }

    pub async fn invoke(
        &self,
        request: wire::InvokeRequest,
        deadline: Instant,
        cancelled: impl Future<Output = ()>,
    ) -> Result<String, RemoteError> {
        self.invoke_validated(request, deadline, cancelled, Ok)
            .await
    }

    /// 核对协议回执和业务正文后再记录健康样本。业务正文格式错误返回 `InvalidReply`。
    pub async fn invoke_validated<T: Send>(
        &self,
        request: wire::InvokeRequest,
        deadline: Instant,
        cancelled: impl Future<Output = ()>,
        validate: impl FnOnce(String) -> Result<T, RemoteError> + Send,
    ) -> Result<T, RemoteError> {
        let request_id = request.request_id.clone();
        self.invoke_transport(
            request,
            deadline,
            cancelled,
            false,
            |mut client, request| async move {
                match client.invoke(request).await {
                    Ok(reply) => PeerResult::Terminal(
                        decode_reply(&request_id, reply.into_inner()).and_then(validate),
                    ),
                    Err(status) => unary_status(status),
                }
            },
        )
        .await
    }

    /// 选择流式 RPC 的调用方只会得到完整、已核验的只读文本。失败不会降级为一元重发。
    pub async fn invoke_stream(
        &self,
        request: wire::InvokeRequest,
        deadline: Instant,
        cancelled: impl Future<Output = ()>,
    ) -> Result<String, RemoteError> {
        let request_id = request.request_id.clone();
        self.invoke_transport(
            request,
            deadline,
            cancelled,
            false,
            |mut client, request| async move {
                match client.invoke_stream(request).await {
                    Ok(stream) => streaming::receive(&request_id, stream.into_inner()).await,
                    // 只有尚未开始的流可以报告接纳拒绝。已接纳流中的异常照常撤销连接。
                    Err(status) if is_admission_rejection(status.code()) => {
                        PeerResult::Declined(status_category(status))
                    }
                    Err(status) => streaming::interrupted(status),
                }
            },
        )
        .await
    }

    async fn invoke_transport<T, F>(
        &self,
        mut request: wire::InvokeRequest,
        deadline: Instant,
        cancelled: impl Future<Output = ()>,
        stateful: bool,
        operation: impl FnOnce(WorkerClient<Channel>, Request<wire::InvokeRequest>) -> F,
    ) -> Result<T, RemoteError>
    where
        F: Future<Output = PeerResult<T>>,
    {
        if self.stateful_only != stateful
            || self.capability.as_deref() != Some(request.capability.as_str())
        {
            return Err(RemoteError::PermissionDenied);
        }
        if request.request_id.trim().is_empty() || request.cancellation_token.trim().is_empty() {
            return Err(RemoteError::InvalidReply);
        }
        if request.input.len() > self.max_input_bytes {
            return Err(RemoteError::ResourceExhausted);
        }
        let generation_lease = self
            .generation
            .as_ref()
            .map(|g| g.enter().ok_or(RemoteError::Unavailable))
            .transpose()?;
        let permit =
            self.state
                .permits
                .clone()
                .try_acquire_owned()
                .map_err(|error| match error {
                    TryAcquireError::Closed => RemoteError::Unavailable,
                    TryAcquireError::NoPermits => RemoteError::ResourceExhausted,
                })?;
        let now = Instant::now();
        let deadline = deadline.min(now.checked_add(self.max_duration).unwrap_or(deadline));
        if deadline <= now {
            return Err(RemoteError::Timeout);
        }
        let wire_limit = SystemTime::now()
            .checked_add(deadline - now)
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .and_then(|time| i64::try_from(time.as_millis()).ok())
            .ok_or(RemoteError::Timeout)?;
        request.deadline_unix_ms = request.deadline_unix_ms.min(wire_limit);
        let request_id = request.request_id.clone();
        let cancel_request = wire::CancelRequest {
            request_id: format!("cancel:{request_id}"),
            cancellation_token: request.cancellation_token.clone(),
            reason: "host_stopped_waiting".into(),
        };
        let client = self.client.clone();
        let active = ActiveCall {
            client: client.clone(),
            request: cancel_request,
            _permit: permit,
            _generation: generation_lease,
            state: self.state.clone(),
            faults: self.faults.clone(),
        };
        let mut cancellation = CancelOnDrop(None);
        let mut sample = None;
        let mut request = Request::new(request);
        request.set_timeout(deadline - now);
        let (outcome, needs_cancel, failed) = tokio::select! {
            biased;
            () = self.cancelled() => (Err(RemoteError::Unavailable), true, None),
            () = cancelled => (Err(RemoteError::Cancelled), true, None),
            () = sleep_until(deadline) => {
                if cancellation.0.is_some() {
                    self.faults.record(WorkerFaultCode::InvocationTimeout);
                }
                (Err(RemoteError::Timeout), true, Some(true))
            },
            response = async {
                // 仅在远端发送路径被轮询后取得健康样本租约。
                sample = self.state.health.as_ref().map(health::RemoteHealth::admit_call).transpose()?;
                cancellation.0 = Some(active);
                Ok::<_, RemoteError>(operation(client, request).await)
            } => {
                match response? {
                    PeerResult::Terminal(result) => {
                        if let Err(error) = &result {
                            let code = match error {
                                RemoteError::InvalidReply | RemoteError::ResourceExhausted => WorkerFaultCode::InvalidReply,
                                _ => WorkerFaultCode::InvocationFailed,
                            };
                            self.faults.record(code);
                        }
                        let failure = match result {
                            Ok(_) => Some(false),
                            Err(RemoteError::PermissionDenied) => None,
                            Err(_) => Some(true),
                        };
                        (result, false, failure)
                    }
                    PeerResult::Declined(error) => (Err(error), false, None),
                    PeerResult::TransportFailure(error) => {
                        self.record_transport_fault(error);
                        (Err(error), false, Some(true))
                    }
                    // 仅宿主取消分支免计分。Worker 主动取消一个已接纳调用属于远端失败。
                    PeerResult::NeedsCancellation(error) => {
                        self.record_transport_fault(error);
                        (Err(error), true, Some(true))
                    }
                    PeerResult::RejectPeer(error) => {
                        self.record_transport_fault(error);
                        self.state.disconnect();
                        (Err(error), true, Some(true))
                    }
                }
            }
        };
        if let (Some(sample), Some(failed)) = (sample.take(), failed) {
            sample.record(failed);
        }
        if !needs_cancel {
            cancellation.0.take();
            return outcome;
        }
        // 取消同一调用标记，等待上限独立于 Worker 处理时间。
        if let Some(active) = cancellation.0.take()
            && let Some(task) = cancel(active)
        {
            // 调用方在等待回执期间也可能撤回 Future，独立任务继续执行核验。
            let _ = task.await;
        }
        outcome
    }

    fn record_transport_fault(&self, error: RemoteError) {
        let code = match error {
            RemoteError::Timeout => WorkerFaultCode::InvocationTimeout,
            RemoteError::InvalidReply | RemoteError::ResourceExhausted => {
                WorkerFaultCode::InvalidReply
            }
            _ => WorkerFaultCode::TransportUnavailable,
        };
        agent_telemetry::event!(Warn, "sandbox_worker_transport_failed");
        tracing::warn!(
            target: crate::LOG_TARGET,
            fault_code = ?code,
            "sandbox_worker_transport_failed"
        );
        self.faults.record(code);
    }
}

async fn verify_worker_health(
    client: &mut WorkerClient<Channel>,
    protocol: &str,
    capabilities: &[String],
) -> Result<(), RemoteError> {
    let reply = client
        .health(wire::HealthRequest {
            request_id: HEALTH_REQUEST.into(),
        })
        .await
        .map_err(status_category)?
        .into_inner();
    if reply.request_id.as_deref() != Some(HEALTH_REQUEST)
        || reply.status != "healthy"
        || reply.protocol_version != protocol
        || reply.capabilities != capabilities
    {
        return Err(RemoteError::InvalidReply);
    }
    Ok(())
}

struct RemoteState {
    permits: Arc<Semaphore>,
    capacity: usize,
    unavailable: watch::Sender<()>,
    health: Option<health::RemoteHealth>,
    migration: std::sync::OnceLock<Arc<migration::MigrationBinding>>,
}

impl RemoteState {
    fn disconnect(&self) {
        self.permits.close();
        self.unavailable.send_replace(());
    }
}

struct ActiveCall {
    client: WorkerClient<Channel>,
    request: wire::CancelRequest,
    state: Arc<RemoteState>,
    faults: WorkerFaultObservation,
    _permit: OwnedSemaphorePermit,
    _generation: Option<crate::worker_host::plugin::ActiveSession>,
}

struct CancelOnDrop(Option<ActiveCall>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        // 内核也可能直接撤回 Future。保留原租约直到取消发送结束。
        if let Some(active) = self.0.take() {
            cancel(active);
        }
    }
}

fn cancel(active: ActiveCall) -> Option<JoinHandle<()>> {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        active.state.disconnect();
        return None;
    };
    Some(runtime.spawn(async move {
        let ActiveCall {
            mut client,
            request,
            state,
            faults,
            _permit,
            _generation,
        } = active;
        let request_id = request.request_id.clone();
        let mut request = Request::new(request);
        request.set_timeout(CANCEL_LIMIT);
        let answer = timeout(CANCEL_LIMIT, client.cancel(request)).await;
        if !matches!(&answer, Ok(Ok(reply)) if confirmed_cancel(&request_id, reply.get_ref())) {
            // 只识别固定故障类别，取消回执的原始内容不进入观测。
            match answer {
                Ok(Ok(_)) => faults.record(WorkerFaultCode::InvalidReply),
                _ => faults.record_unattributed_disconnect(),
            }
            state.disconnect();
        }
    }))
}

fn confirmed_cancel(request_id: &str, reply: &wire::CancelResponse) -> bool {
    reply.request_id == request_id
        && reply.status == "cancelled"
        && reply.side_effect_state == "None"
        && reply.error.is_none()
}

fn decode_reply(request_id: &str, reply: wire::InvokeResponse) -> Result<String, RemoteError> {
    if reply.request_id != request_id || reply.side_effect_state != "None" {
        return Err(RemoteError::InvalidReply);
    }
    match reply.status.as_str() {
        "completed" if reply.error.is_none() => {
            if reply.output.len() > MAX_TEXT_BYTES {
                return Err(RemoteError::ResourceExhausted);
            }
            String::from_utf8(reply.output).map_err(|_| RemoteError::InvalidReply)
        }
        "cancelled" if reply.output.is_empty() => Err(RemoteError::Cancelled),
        "failed" if reply.output.is_empty() => Err(RemoteError::Unavailable),
        _ => Err(RemoteError::InvalidReply),
    }
}

fn status_category(status: Status) -> RemoteError {
    match status.code() {
        Code::Cancelled => RemoteError::Cancelled,
        Code::DeadlineExceeded => RemoteError::Timeout,
        Code::InvalidArgument => RemoteError::InvalidReply,
        Code::ResourceExhausted => RemoteError::ResourceExhausted,
        Code::PermissionDenied | Code::Unauthenticated => RemoteError::PermissionDenied,
        _ => RemoteError::Unavailable,
    }
}

fn is_admission_rejection(code: Code) -> bool {
    matches!(
        code,
        Code::InvalidArgument
            | Code::FailedPrecondition
            | Code::AlreadyExists
            | Code::PermissionDenied
            | Code::Unauthenticated
            | Code::ResourceExhausted
    )
}

fn unary_status<T>(status: Status) -> PeerResult<T> {
    let code = status.code();
    let category = status_category(status);
    match code {
        Code::Cancelled | Code::DeadlineExceeded => PeerResult::NeedsCancellation(category),
        code if is_admission_rejection(code) => PeerResult::Declined(category),
        _ => PeerResult::TransportFailure(category),
    }
}

#[cfg(test)]
#[path = "../../tests/unit/worker_host/remote/tests.rs"]
mod tests;
