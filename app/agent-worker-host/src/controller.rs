//! Host 握手、调用租约、取消、健康和排空关闭。

use super::*;
use std::collections::BTreeMap;
use std::fmt;
use std::time::{Duration, Instant};
use thiserror::Error;

mod lifecycle;

struct InvocationLease {
    request: InvokeRequest,
    deadline: Instant,
}

#[derive(Debug, Error, Eq, PartialEq)]
pub enum HostError {
    #[error("host is not ready: {0:?}")]
    InvalidState(HostState),
    #[error("handshake nonce is invalid or already consumed")]
    InvalidHandshake,
    #[error("required handshake field is empty: {0}")]
    InvalidHandshakeField(&'static str),
    #[error("invocation field is empty: {0}")]
    InvalidInvocationField(&'static str),
    #[error("invocation deadline exceeds host limit")]
    DeadlineExceeded,
    #[error("host concurrency limit is exhausted")]
    ConcurrencyExhausted,
    #[error("invocation does not exist: {0}")]
    InvocationNotFound(String),
    #[error("request id was reused with different invocation parameters")]
    InvocationConflict,
    #[error("invocation or drain deadline has expired")]
    DeadlineExpired,
    #[error("cancel request field is empty: {0}")]
    InvalidCancelField(&'static str),
    #[error("shutdown deadline must be between 1 ms and 60 seconds")]
    InvalidShutdownDeadline,
    #[error("shutdown request id must not be empty")]
    InvalidShutdownField,
}

/// 管理一次 Worker/WASM Host 会话和活动调用租约。
pub struct HostController {
    state: HostState,
    launch_nonce: String,
    protocol_version: String,
    capabilities: Vec<String>,
    limits: ResourceLimits,
    invocations: BTreeMap<String, InvocationLease>,
    drain_deadline: Option<Instant>,
}

impl fmt::Debug for HostController {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // 诊断只报告进程状态和数量。握手凭据及调用输入留在 Worker 边界内。
        formatter
            .debug_struct("HostController")
            .field("state", &self.state)
            .field("protocol_version", &self.protocol_version)
            .field("active_invocations", &self.invocations.len())
            .finish_non_exhaustive()
    }
}

impl HostController {
    /// 创建等待一次性握手的 Host 控制器。
    pub fn new(
        launch_nonce: impl Into<String>,
        protocol_version: impl Into<String>,
        capabilities: Vec<String>,
        limits: ResourceLimits,
    ) -> Self {
        Self {
            state: HostState::AwaitingHandshake,
            launch_nonce: launch_nonce.into(),
            protocol_version: protocol_version.into(),
            capabilities,
            limits,
            invocations: BTreeMap::new(),
            drain_deadline: None,
        }
    }

    pub fn state(&self) -> HostState {
        self.state
    }

    /// 校验一次性 nonce 和协议字段，成功后才允许调用。
    pub fn handshake(&mut self, request: HandshakeRequest) -> Result<HandshakeResponse, HostError> {
        if self.state != HostState::AwaitingHandshake {
            return Err(HostError::InvalidHandshake);
        }
        for (name, value) in [
            ("request_id", request.request_id.as_str()),
            ("launch_nonce", request.launch_nonce.as_str()),
            ("plugin_id", request.plugin_id.as_str()),
            ("plugin_version", request.plugin_version.as_str()),
            ("host_api_range", request.host_api_range.as_str()),
            ("protocol_version", request.protocol_version.as_str()),
            ("capability_digest", request.capability_digest.as_str()),
        ] {
            if value.trim().is_empty() {
                return Err(HostError::InvalidHandshakeField(name));
            }
        }
        if request.launch_nonce != self.launch_nonce
            || request.protocol_version != self.protocol_version
        {
            return Err(HostError::InvalidHandshake);
        }
        self.state = HostState::Ready;
        self.launch_nonce.clear();
        Ok(HandshakeResponse {
            request_id: request.request_id,
            accepted: true,
            host_protocol_version: self.protocol_version.clone(),
            capabilities: self.capabilities.clone(),
        })
    }

    /// 预留一次调用租约。真正的 IPC/WASM 执行由上层适配器完成。
    pub fn invoke(&mut self, request: &InvokeRequest) -> Result<InvokeResponse, HostError> {
        self.invoke_at(request, Instant::now())
    }

    /// 使用调用边界的单调时钟预留租约。重试继续沿用首次接纳的截止时间。
    pub fn invoke_at(
        &mut self,
        request: &InvokeRequest,
        now: Instant,
    ) -> Result<InvokeResponse, HostError> {
        self.admit_at(request, now)
            .map(InvocationAdmission::into_response)
    }

    /// 将新调用和活动租约重试区分开。应用层仍负责已结束调用的持久化去重。
    pub fn admit_at(
        &mut self,
        request: &InvokeRequest,
        now: Instant,
    ) -> Result<InvocationAdmission, HostError> {
        if !matches!(self.state, HostState::Ready | HostState::Degraded) {
            return Err(HostError::InvalidState(self.state));
        }
        for (name, value) in [
            ("request_id", request.request_id.as_str()),
            ("trace_id", request.trace_id.as_str()),
            ("capability", request.capability.as_str()),
            ("idempotency_key", request.idempotency_key.as_str()),
        ] {
            if value.trim().is_empty() {
                return Err(HostError::InvalidInvocationField(name));
            }
        }
        if request.deadline_ms == 0 || request.deadline_ms > self.limits.max_deadline_ms {
            return Err(HostError::DeadlineExceeded);
        }
        if let Some(existing) = self.invocations.get(&request.request_id) {
            if &existing.request != request {
                return Err(HostError::InvocationConflict);
            }
            if now >= existing.deadline {
                return Err(HostError::DeadlineExpired);
            }
            return Ok(InvocationAdmission::Existing(accepted_response(
                request.request_id.clone(),
            )));
        }
        if self.invocations.len() >= self.limits.max_concurrency {
            return Err(HostError::ConcurrencyExhausted);
        }
        let deadline = now
            .checked_add(Duration::from_millis(request.deadline_ms))
            .ok_or(HostError::DeadlineExceeded)?;
        self.invocations.insert(
            request.request_id.clone(),
            InvocationLease {
                request: request.clone(),
                deadline,
            },
        );
        Ok(InvocationAdmission::New(accepted_response(
            request.request_id.clone(),
        )))
    }

    /// 取消活动租约并返回取消结果，避免在 Host 层重放外部副作用。
    pub fn cancel(&mut self, request: CancelRequest) -> Result<InvokeResponse, HostError> {
        if !matches!(
            self.state,
            HostState::Ready | HostState::Degraded | HostState::Draining
        ) {
            return Err(HostError::InvalidState(self.state));
        }
        for (name, value) in [
            ("request_id", request.request_id.as_str()),
            ("target_request_id", request.target_request_id.as_str()),
            ("reason", request.reason.as_str()),
        ] {
            if value.trim().is_empty() {
                return Err(HostError::InvalidCancelField(name));
            }
        }
        self.invocations
            .remove(&request.target_request_id)
            .ok_or_else(|| HostError::InvocationNotFound(request.target_request_id.clone()))?;
        self.finish_drain_if_idle();
        Ok(InvokeResponse {
            request_id: request.target_request_id,
            status: InvokeStatus::Cancelled,
            output: None,
            side_effect_state: SideEffectState::OutcomeUnknown,
            usage: Usage::default(),
        })
    }

    /// 提交已完成调用并释放并发租约。排空状态下最后一个调用完成后自动停止。
    pub fn complete(
        &mut self,
        request_id: &str,
        output: String,
        side_effect_state: SideEffectState,
        usage: Usage,
    ) -> Result<InvokeResponse, HostError> {
        self.complete_at(request_id, output, side_effect_state, usage, Instant::now())
    }

    /// 在计时器和执行结果竞争时，以截止时间为准。逾期租约由计时器转交对账。
    pub fn complete_at(
        &mut self,
        request_id: &str,
        output: String,
        side_effect_state: SideEffectState,
        usage: Usage,
        now: Instant,
    ) -> Result<InvokeResponse, HostError> {
        let lease = self
            .invocations
            .get(request_id)
            .ok_or_else(|| HostError::InvocationNotFound(request_id.to_owned()))?;
        if now >= lease.deadline || self.drain_deadline.is_some_and(|deadline| now >= deadline) {
            return Err(HostError::DeadlineExpired);
        }
        self.invocations.remove(request_id);
        self.finish_drain_if_idle();
        Ok(InvokeResponse {
            request_id: request_id.to_owned(),
            status: InvokeStatus::Completed,
            output: Some(output),
            side_effect_state,
            usage,
        })
    }
}

fn accepted_response(request_id: String) -> InvokeResponse {
    InvokeResponse {
        request_id,
        status: InvokeStatus::Accepted,
        output: None,
        side_effect_state: SideEffectState::IntentRecorded,
        usage: Usage::default(),
    }
}
