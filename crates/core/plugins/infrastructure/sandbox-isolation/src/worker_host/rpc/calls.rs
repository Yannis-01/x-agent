//! Worker 租约、完整请求绑定和取消路由。

use super::*;
use crate::worker_host::{InterruptionReason, ProbeOutcome, SideEffectState, WorkerFaultCode};
use futures_util::FutureExt;
use sha2::{Digest, Sha256};
use std::panic::AssertUnwindSafe;
use tokio::sync::oneshot;

pub(super) struct ActiveCall {
    request: wire::InvokeRequest,
    admission: health::Admission,
    stop: oneshot::Sender<StopReason>,
}

#[derive(Clone, Copy)]
enum StopReason {
    Cancelled,
    Deadline,
    WorkerLost,
}

impl StopReason {
    fn response(self, request_id: String) -> wire::InvokeResponse {
        wire::InvokeResponse {
            request_id,
            status: match self {
                Self::Cancelled => "cancelled",
                Self::Deadline => "timed_out",
                Self::WorkerLost => "failed",
            }
            .into(),
            side_effect_state: "OutcomeUnknown".into(),
            error: Some(wire::Error {
                code: "side_effect_unknown".into(),
                message: "worker invocation outcome must be reconciled".into(),
                retryable: false,
                ..Default::default()
            }),
            ..Default::default()
        }
    }
}

impl State {
    fn owns_call(&self, request: &wire::InvokeRequest) -> bool {
        self.calls
            .get(&request.request_id)
            .is_some_and(|call| call.request.cancellation_token == request.cancellation_token)
    }

    pub(super) fn interrupt_calls(
        &mut self,
        interruptions: &[InterruptedInvocation],
        now: Instant,
    ) {
        for interruption in interruptions {
            if let Some(call) = self.calls.remove(&interruption.request_id) {
                match interruption.reason {
                    InterruptionReason::WorkerFailed | InterruptionReason::InvocationDeadline => {
                        self.health.record(call.admission, now, true);
                    }
                    InterruptionReason::ForcedShutdown | InterruptionReason::DrainDeadline => {
                        self.health.cancel(call.admission);
                    }
                }
                let reason = match interruption.reason {
                    InterruptionReason::ForcedShutdown => StopReason::Cancelled,
                    InterruptionReason::WorkerFailed => StopReason::WorkerLost,
                    InterruptionReason::InvocationDeadline | InterruptionReason::DrainDeadline => {
                        StopReason::Deadline
                    }
                };
                let _ = call.stop.send(reason);
            }
        }
    }
}

impl WorkerRpc {
    pub(super) async fn invoke_read(
        &self,
        request: wire::InvokeRequest,
    ) -> Result<wire::InvokeResponse, Status> {
        let generation_lease = self
            .0
            .generation
            .get()
            .map(|g| {
                g.enter()
                    .ok_or_else(|| Status::unavailable("worker host generation closed"))
            })
            .transpose()?;
        let Some(stopped) = self.admit_read(&request)? else {
            return Ok(wire::InvokeResponse {
                request_id: request.request_id,
                status: "accepted".into(),
                side_effect_state: "IntentRecorded".into(),
                ..Default::default()
            });
        };
        // 用服务端任务持有租约和读取 future。撤回单条 RPC 只丢弃响应接收者，
        // 显式取消、到期或连接关闭仍从控制器发送停止信号。
        let owner = self.clone();
        tokio::spawn(async move {
            let _lease = generation_lease;
            owner.run_read(request, stopped).await
        })
        .await
        .map_err(|_| Status::internal("worker invocation task ended unexpectedly"))?
    }

    async fn run_read(
        &self,
        mut request: wire::InvokeRequest,
        mut stopped: oneshot::Receiver<StopReason>,
    ) -> Result<wire::InvokeResponse, Status> {
        let result = tokio::select! {
            biased;
            reason = &mut stopped => return Ok(reason.unwrap_or(StopReason::WorkerLost).response(request.request_id)),
            response = AssertUnwindSafe(self.0.worker.invoke(&request.capability, std::mem::take(&mut request.input))).catch_unwind() => response,
        };
        match result {
            Ok(response) => {
                if let Some(response) = self.complete_read(&request, response)? {
                    return Ok(response);
                }
            }
            Err(_) => {
                if self.fail_read(&request)? {
                    return Ok(StopReason::WorkerLost.response(request.request_id));
                }
            }
        }
        // 完成与中止同时发生时，以控制器中已提交的状态为准。
        Ok(stopped
            .await
            .unwrap_or(StopReason::WorkerLost)
            .response(request.request_id))
    }

    fn admit_read(
        &self,
        request: &wire::InvokeRequest,
    ) -> Result<Option<oneshot::Receiver<StopReason>>, Status> {
        let mut state = self.authorized_state()?;
        if !matches!(
            *self.0.readiness.borrow(),
            WorkerReadiness::Ready | WorkerReadiness::Draining | WorkerReadiness::Closed
        ) {
            return Err(Status::unavailable(
                "worker startup probe has not succeeded",
            ));
        }
        required(&[
            &request.request_id,
            &request.trace_id,
            &request.session_id,
            &request.turn_id,
            &request.capability,
            &request.cancellation_token,
            &request.idempotency_key,
        ])?;
        if !self.0.config.capabilities.contains(&request.capability) {
            return Err(Status::permission_denied(
                "worker capability is not allowed",
            ));
        }
        if let Some(existing) = state.calls.get(&request.request_id) {
            if &existing.request != request {
                return Err(Status::already_exists("conflicting worker invocation"));
            }
            remaining_ms(request.deadline_unix_ms)?;
            return Ok(None);
        }
        // 即便原租约已经释放，该令牌也不能再指向同连接的其他调用。
        let token: [u8; 32] = Sha256::digest(request.cancellation_token.as_bytes()).into();
        if state.used_cancel_tokens.contains(&token) {
            return Err(Status::already_exists(
                "worker cancellation token is already bound",
            ));
        }
        let now = Instant::now();
        let remaining = remaining_ms(request.deadline_unix_ms)?;
        // 先校验宿主调用上限。探测的较短期限不能放宽请求期限约束。
        if remaining > self.0.config.limits.max_deadline_ms {
            return Err(status_for(HostError::DeadlineExceeded));
        }
        let deadline_ms = state.health.deadline(now, remaining)?;
        state
            .host
            .invoke_at(
                &crate::worker_host::InvokeRequest {
                    request_id: request.request_id.clone(),
                    trace_id: request.trace_id.clone(),
                    capability: request.capability.clone(),
                    // RPC 按完整字节绑定上下文。生命周期控制器只需记录调用身份和期限。
                    input: String::new(),
                    deadline_ms,
                    idempotency_key: request.idempotency_key.clone(),
                },
                now,
            )
            .map_err(status_for)?;
        state.used_cancel_tokens.insert(token);
        let (stop, stopped) = oneshot::channel();
        let admission = state.health.admit(now);
        state.calls.insert(
            request.request_id.clone(),
            ActiveCall {
                request: request.clone(),
                admission,
                stop,
            },
        );
        self.0.deadline_changed.notify_one();
        Ok(Some(stopped))
    }

    fn complete_read(
        &self,
        request: &wire::InvokeRequest,
        result: Result<Vec<u8>, WorkerReadError>,
    ) -> Result<Option<wire::InvokeResponse>, Status> {
        let mut state = self.state()?;
        let request_id = request.request_id.as_str();
        // 取消后另一个调用可能重用 request_id。旧任务只能关闭其原始令牌绑定的租约。
        if !state.owns_call(request) {
            return Ok(None);
        }
        let now = Instant::now();
        match state.host.complete_at(
            request_id,
            String::new(),
            SideEffectState::None,
            crate::worker_host::Usage::default(),
            now,
        ) {
            Ok(_) => {
                if result.is_err() {
                    self.0.faults.record(WorkerFaultCode::HostAdapterFailed);
                }
                if let Some(call) = state.calls.remove(request_id) {
                    state.health.record(call.admission, now, result.is_err());
                }
                self.state_changed(state.host.state());
                Ok(Some(match result {
                    Ok(output) => wire::InvokeResponse {
                        request_id: request_id.into(),
                        status: "completed".into(),
                        output,
                        side_effect_state: "None".into(),
                        ..Default::default()
                    },
                    Err(_) => wire::InvokeResponse {
                        request_id: request_id.into(),
                        status: "failed".into(),
                        side_effect_state: "None".into(),
                        error: Some(wire::Error {
                            code: "internal".into(),
                            message: "worker read failed".into(),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                }))
            }
            Err(HostError::InvocationNotFound(_)) => Ok(None),
            Err(HostError::DeadlineExpired) => {
                drop(state);
                self.check_deadlines();
                Ok(None)
            }
            Err(error) => Err(status_for(error)),
        }
    }

    fn fail_read(&self, request: &wire::InvokeRequest) -> Result<bool, Status> {
        let mut state = self.state()?;
        if !state.owns_call(request) {
            return Ok(false);
        }
        // 读取实现失效时释放自己的租约，对账交给报告接收者。
        state
            .host
            .cancel(crate::worker_host::CancelRequest {
                request_id: request.request_id.clone(),
                target_request_id: request.request_id.clone(),
                reason: "worker read task failed".into(),
            })
            .map_err(status_for)?;
        if let Some(call) = state.calls.remove(&request.request_id) {
            state.health.record(call.admission, Instant::now(), true);
        }
        self.0.faults.record(WorkerFaultCode::HostAdapterFailed);
        let host_state = state.host.state();
        drop(state);
        self.report(vec![InterruptedInvocation {
            request_id: request.request_id.clone(),
            idempotency_key: request.idempotency_key.clone(),
            reason: InterruptionReason::WorkerFailed,
            side_effect_state: SideEffectState::OutcomeUnknown,
        }]);
        self.state_changed(host_state);
        Ok(true)
    }

    pub(super) fn cancel_read(
        &self,
        request: wire::CancelRequest,
    ) -> Result<wire::CancelResponse, Status> {
        let mut state = self.authorized_state()?;
        required(&[
            &request.request_id,
            &request.cancellation_token,
            &request.reason,
        ])?;
        let target_request_id = state
            .calls
            .values()
            .find(|call| call.request.cancellation_token == request.cancellation_token)
            .map(|call| call.request.request_id.clone())
            .ok_or_else(|| Status::not_found("worker invocation not found"))?;
        state
            .host
            .cancel(crate::worker_host::CancelRequest {
                request_id: request.request_id.clone(),
                target_request_id: target_request_id.clone(),
                reason: request.reason,
            })
            .map_err(status_for)?;
        if let Some(call) = state.calls.remove(&target_request_id) {
            state.health.cancel(call.admission);
            let _ = call.stop.send(StopReason::Cancelled);
        }
        self.state_changed(state.host.state());
        Ok(wire::CancelResponse {
            request_id: request.request_id,
            status: "cancelled".into(),
            side_effect_state: "OutcomeUnknown".into(),
            ..Default::default()
        })
    }

    pub(super) fn check_deadlines(&self) {
        if let Ok(mut state) = self.state() {
            let now = Instant::now();
            let interrupted = state.host.poll_deadlines_at(now);
            if interrupted
                .iter()
                .any(|call| call.reason == InterruptionReason::InvocationDeadline)
            {
                self.0.faults.record(WorkerFaultCode::InvocationTimeout);
            }
            state.interrupt_calls(&interrupted, now);
            let host_state = state.host.state();
            drop(state);
            self.report(interrupted);
            self.state_changed(host_state);
        }
    }

    pub(super) fn disconnected(&self) {
        if let Ok(mut state) = self.state() {
            self.record_readiness_disconnect(&state);
            state.authorized = false;
            if let Ok(interrupted) = state.host.record_probe(ProbeOutcome::Unhealthy) {
                state.interrupt_calls(&interrupted, Instant::now());
                drop(state);
                self.report(interrupted);
            }
        }
    }

    pub(super) fn state_changed(&self, state: HostState) {
        if state == HostState::Stopped {
            self.0.stopping.notify_one();
        }
        self.0.deadline_changed.notify_one();
    }

    pub(super) async fn supervise_deadlines(&self) {
        loop {
            let deadline = self
                .state()
                .ok()
                .and_then(|state| state.host.next_deadline());
            if let Some(deadline) = deadline {
                tokio::select! {
                    _ = self.0.deadline_changed.notified() => {}
                    _ = tokio::time::sleep_until(deadline.into()) => self.check_deadlines(),
                }
            } else {
                self.0.deadline_changed.notified().await;
            }
        }
    }
}
