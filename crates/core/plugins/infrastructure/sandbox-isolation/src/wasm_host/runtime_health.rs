//! WASI 宿主使用插件管理器的同一套业务滑窗、P95 和冷却状态机。

use agent_runtime_health::{
    HealthAdmissionKind, InvalidRuntimeHealthPolicy, RuntimeHealth, RuntimeHealthAdmission,
    RuntimeHealthPolicy, RuntimeHealthReport,
};
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};
use thiserror::Error;

#[cfg(test)]
#[path = "../../tests/unit/wasm_host/runtime_health/tests.rs"]
mod tests;

#[derive(Debug, Error)]
pub enum WasiHealthError {
    #[error(transparent)]
    InvalidPolicy(#[from] InvalidRuntimeHealthPolicy),
    #[error("WASI health state is unavailable")]
    Unavailable,
}

/// 由 WASI 宿主按精确签名包共享。调用方提供时钟以便在测试中推进冷却和窗口。
pub struct WasiRuntimeHealth {
    state: Mutex<RuntimeHealth>,
}

impl WasiRuntimeHealth {
    pub fn new(policy: RuntimeHealthPolicy) -> Result<Self, WasiHealthError> {
        Ok(Self {
            state: Mutex::new(RuntimeHealth::new(policy)?),
        })
    }

    /// 业务调用只在熔断器关闭时接纳。租约期间不持有状态锁。
    pub fn admit_call(&self, now: Instant) -> Option<WasiHealthSample<'_>> {
        self.admit(now, HealthAdmissionKind::Regular)
    }

    /// 冷却结束后只接纳一项合成探测，业务请求不得占用该租约。
    pub fn admit_probe(&self, now: Instant) -> Option<WasiHealthSample<'_>> {
        self.admit(now, HealthAdmissionKind::Probe)
    }

    pub fn next_probe_in(&self, now: Instant) -> Option<Duration> {
        self.state.lock().ok()?.next_probe_in(now)
    }

    pub fn reconfigure(
        &self,
        policy: RuntimeHealthPolicy,
        now: Instant,
    ) -> Result<(), WasiHealthError> {
        self.state
            .lock()
            .map_err(|_| WasiHealthError::Unavailable)?
            .reconfigure(policy, now)?;
        Ok(())
    }

    pub fn report(&self, now: Instant) -> Option<RuntimeHealthReport> {
        Some(self.state.lock().ok()?.report(now))
    }

    fn admit(&self, now: Instant, kind: HealthAdmissionKind) -> Option<WasiHealthSample<'_>> {
        let mut state = self.state.lock().ok()?;
        if state.admission_kind(now) != Some(kind) {
            return None;
        }
        Some(WasiHealthSample {
            health: self,
            kind,
            admission: Some(state.admit(now)?),
        })
    }
}

/// 调用结束时消费租约。取消或主动放弃结果时由 Drop 归还，不计入健康失败。
pub struct WasiHealthSample<'a> {
    health: &'a WasiRuntimeHealth,
    kind: HealthAdmissionKind,
    admission: Option<RuntimeHealthAdmission>,
}

impl WasiHealthSample<'_> {
    pub fn record(mut self, end: Instant, failed: bool) {
        if let Some(admission) = self.admission.take()
            && let Ok(mut state) = self.health.state.lock()
        {
            match self.kind {
                HealthAdmissionKind::Regular => state.record(admission, end, failed),
                HealthAdmissionKind::Probe => state.complete_probe(admission, end, failed),
            }
        }
    }
}

impl Drop for WasiHealthSample<'_> {
    fn drop(&mut self) {
        if let Some(admission) = self.admission.take()
            && let Ok(mut state) = self.health.state.lock()
        {
            state.cancel(admission);
        }
    }
}
