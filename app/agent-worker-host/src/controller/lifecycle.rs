//! 本机 Worker 健康探测、租约超时与排空状态。

use super::*;

const MAX_DRAIN_DEADLINE_MS: u64 = 60_000;

impl HostController {
    pub fn health(&self) -> HealthResponse {
        let status = match self.state {
            HostState::AwaitingHandshake => HealthStatus::Starting,
            HostState::Ready => HealthStatus::Healthy,
            HostState::Degraded => HealthStatus::Degraded,
            HostState::Draining => HealthStatus::Draining,
            HostState::Stopped => HealthStatus::Stopped,
            HostState::Failed => HealthStatus::Unhealthy,
        };
        HealthResponse {
            status,
            active_invocations: self.invocations.len(),
            detail: format!("host state: {:?}", self.state),
        }
    }

    /// 记录监督器的探测结果。Worker 失效时汇报所有仍未确认结果的活动调用。
    pub fn record_probe(
        &mut self,
        outcome: ProbeOutcome,
    ) -> Result<Vec<InterruptedInvocation>, HostError> {
        match (self.state, outcome) {
            (
                HostState::AwaitingHandshake
                | HostState::Ready
                | HostState::Degraded
                | HostState::Draining,
                ProbeOutcome::Unhealthy,
            ) => {
                self.state = HostState::Failed;
                self.drain_deadline = None;
                Ok(self.interrupt_all(InterruptionReason::WorkerFailed))
            }
            (HostState::Ready | HostState::Degraded, ProbeOutcome::Healthy) => {
                self.state = HostState::Ready;
                Ok(Vec::new())
            }
            (HostState::Ready | HostState::Degraded, ProbeOutcome::Degraded) => {
                self.state = HostState::Degraded;
                Ok(Vec::new())
            }
            (HostState::Draining, _) => Ok(Vec::new()),
            _ => Err(HostError::InvalidState(self.state)),
        }
    }

    /// 返回监督器应安排检查的最近单调时钟位置。
    pub fn next_deadline(&self) -> Option<Instant> {
        self.invocations
            .values()
            .map(|lease| lease.deadline)
            .chain(self.drain_deadline)
            .min()
    }

    /// 通过监督器的定时检查回收逾期租约，结果仍由应用层根据账本确认。
    pub fn poll_deadlines_at(&mut self, now: Instant) -> Vec<InterruptedInvocation> {
        let interrupted = if self.drain_deadline.is_some_and(|deadline| now >= deadline) {
            self.interrupt_all(InterruptionReason::DrainDeadline)
        } else {
            let mut interrupted = Vec::new();
            self.invocations.retain(|_, lease| {
                if now < lease.deadline {
                    return true;
                }
                interrupted.push(interruption(
                    &lease.request,
                    InterruptionReason::InvocationDeadline,
                ));
                false
            });
            interrupted
        };
        self.finish_drain_if_idle();
        interrupted
    }

    pub fn shutdown(&mut self, request: ShutdownRequest) -> Result<ShutdownReport, HostError> {
        self.shutdown_at(request, Instant::now())
    }

    /// 关闭后拒绝所有新调用。重试可缩短排空期限，保留已设定的最早截止时间。
    pub fn shutdown_at(
        &mut self,
        request: ShutdownRequest,
        now: Instant,
    ) -> Result<ShutdownReport, HostError> {
        if request.request_id.trim().is_empty() {
            return Err(HostError::InvalidShutdownField);
        }
        if !(1..=MAX_DRAIN_DEADLINE_MS).contains(&request.deadline_ms) {
            return Err(HostError::InvalidShutdownDeadline);
        }
        let deadline = now
            .checked_add(Duration::from_millis(request.deadline_ms))
            .ok_or(HostError::InvalidShutdownDeadline)?;
        let interrupted = if self.state == HostState::Stopped {
            Vec::new()
        } else {
            self.state = HostState::Draining;
            self.drain_deadline = Some(
                self.drain_deadline
                    .map_or(deadline, |current| current.min(deadline)),
            );
            if request.force {
                self.interrupt_all(InterruptionReason::ForcedShutdown)
            } else {
                self.poll_deadlines_at(now)
            }
        };
        self.finish_drain_if_idle();
        Ok(ShutdownReport {
            state: self.state,
            active_invocations: self.invocations.len(),
            interrupted,
        })
    }

    pub(super) fn finish_drain_if_idle(&mut self) {
        if self.state == HostState::Draining && self.invocations.is_empty() {
            self.state = HostState::Stopped;
            self.drain_deadline = None;
        }
    }

    fn interrupt_all(&mut self, reason: InterruptionReason) -> Vec<InterruptedInvocation> {
        std::mem::take(&mut self.invocations)
            .into_values()
            .map(|lease| interruption(&lease.request, reason))
            .collect()
    }
}

fn interruption(request: &InvokeRequest, reason: InterruptionReason) -> InterruptedInvocation {
    InterruptedInvocation {
        request_id: request.request_id.clone(),
        idempotency_key: request.idempotency_key.clone(),
        reason,
        side_effect_state: SideEffectState::OutcomeUnknown,
    }
}
