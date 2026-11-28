//! Worker/WASM Host 执行器生命周期适配。

use crate::worker_host::{
    CancelRequest, HandshakeRequest, HealthResponse, HostController, HostError, HostState,
    InterruptedInvocation, InvocationAdmission, InvokeRequest, InvokeResponse, ProbeOutcome,
    ResourceLimits, ShutdownReport, ShutdownRequest, SideEffectState, Usage,
};
use std::{fmt, time::Instant};
use thiserror::Error;

/// 执行器级错误，保留 Host 原始错误以便应用层决定重试或进入对账。
#[derive(Debug, Error, Eq, PartialEq)]
pub enum ExecutorError {
    #[error(transparent)]
    Host(#[from] HostError),
    #[error("executor identity is empty: {0}")]
    InvalidIdentity(&'static str),
    #[error("executor is already initialized")]
    AlreadyInitialized,
}

/// 负责一个 Worker/WASM 实例生命周期的执行器。
pub struct Executor {
    host: HostController,
    launch_nonce: String,
    plugin_id: String,
    plugin_version: String,
    protocol_version: String,
}

impl fmt::Debug for Executor {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Executor")
            .field("plugin_id", &self.plugin_id)
            .field("plugin_version", &self.plugin_version)
            .field("host", &self.host)
            .finish_non_exhaustive()
    }
}

impl Executor {
    /// 创建尚未握手的执行器，调用前必须完成 `handshake`。
    pub fn new(
        launch_nonce: impl Into<String>,
        plugin_id: impl Into<String>,
        plugin_version: impl Into<String>,
        protocol_version: impl Into<String>,
        capabilities: Vec<String>,
        limits: ResourceLimits,
    ) -> Result<Self, ExecutorError> {
        let plugin_id = plugin_id.into();
        let plugin_version = plugin_version.into();
        let protocol_version = protocol_version.into();
        let launch_nonce = launch_nonce.into();
        for (name, value) in [
            ("launch_nonce", launch_nonce.as_str()),
            ("plugin_id", plugin_id.as_str()),
            ("plugin_version", plugin_version.as_str()),
            ("protocol_version", protocol_version.as_str()),
        ] {
            if value.trim().is_empty() {
                return Err(ExecutorError::InvalidIdentity(name));
            }
        }
        Ok(Self {
            host: HostController::new(
                launch_nonce.clone(),
                protocol_version.clone(),
                capabilities,
                limits,
            ),
            launch_nonce,
            plugin_id,
            plugin_version,
            protocol_version,
        })
    }

    /// 完成 Host 握手，校验插件身份和协议版本。
    pub fn handshake(
        &mut self,
        request_id: impl Into<String>,
        capability_digest: impl Into<String>,
    ) -> Result<(), ExecutorError> {
        let request_id = request_id.into();
        let capability_digest = capability_digest.into();
        let request = HandshakeRequest {
            request_id,
            launch_nonce: self.launch_nonce.clone(),
            plugin_id: self.plugin_id.clone(),
            plugin_version: self.plugin_version.clone(),
            host_api_range: self.protocol_version.clone(),
            protocol_version: self.protocol_version.clone(),
            capability_digest: capability_digest.clone(),
        };
        self.handshake_worker(request, &capability_digest)
    }

    /// 接受 Worker 实际回传的身份。期望摘要来自已验证的 Manifest。
    /// 只有身份核对成功后才使用 Host 的一次性 nonce。
    pub fn handshake_worker(
        &mut self,
        request: HandshakeRequest,
        expected_capability_digest: &str,
    ) -> Result<(), ExecutorError> {
        if request.plugin_id != self.plugin_id
            || request.plugin_version != self.plugin_version
            || request.capability_digest != expected_capability_digest
        {
            return Err(HostError::InvalidHandshake.into());
        }
        let response = self.host.handshake(request)?;
        if !response.accepted {
            return Err(ExecutorError::Host(HostError::InvalidHandshake));
        }
        self.launch_nonce.clear();
        Ok(())
    }

    /// 将一次调用提交给 Host，返回已记录 Intent 的调用结果。
    pub fn invoke(&mut self, request: &InvokeRequest) -> Result<InvokeResponse, ExecutorError> {
        Ok(self.host.invoke(request)?)
    }

    /// 返回是否需要发送新的执行请求。重复接纳直接返回既有租约状态。
    pub fn admit(&mut self, request: &InvokeRequest) -> Result<InvocationAdmission, ExecutorError> {
        Ok(self.host.admit_at(request, Instant::now())?)
    }

    pub fn invoke_at(
        &mut self,
        request: &InvokeRequest,
        now: Instant,
    ) -> Result<InvokeResponse, ExecutorError> {
        Ok(self.host.invoke_at(request, now)?)
    }

    /// 提交执行结果并释放调用租约。
    pub fn complete(
        &mut self,
        request_id: &str,
        output: impl Into<String>,
        side_effect_state: SideEffectState,
        usage: Usage,
    ) -> Result<InvokeResponse, ExecutorError> {
        Ok(self
            .host
            .complete(request_id, output.into(), side_effect_state, usage)?)
    }

    /// 取消调用并把未确认副作用转换成 `OutcomeUnknown`。
    pub fn cancel(&mut self, request: CancelRequest) -> Result<InvokeResponse, ExecutorError> {
        Ok(self.host.cancel(request)?)
    }

    /// 进入排空状态并返回所有需登记为未确认的调用。
    pub fn shutdown(&mut self, request: ShutdownRequest) -> Result<ShutdownReport, ExecutorError> {
        Ok(self.host.shutdown(request)?)
    }

    pub fn health(&self) -> HealthResponse {
        self.host.health()
    }

    pub fn record_probe(
        &mut self,
        outcome: ProbeOutcome,
    ) -> Result<Vec<InterruptedInvocation>, ExecutorError> {
        Ok(self.host.record_probe(outcome)?)
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        self.host.next_deadline()
    }

    /// 调用方定时检查后需要把未确认结果提交给应用层账本。
    pub fn poll_deadlines_at(&mut self, now: Instant) -> Vec<InterruptedInvocation> {
        self.host.poll_deadlines_at(now)
    }

    pub fn state(&self) -> HostState {
        self.host.state()
    }
}

#[cfg(test)]
#[path = "../../tests/unit/worker_host/execution/tests.rs"]
mod tests;
