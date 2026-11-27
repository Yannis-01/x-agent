//! 读取已认证入站连接持有的实际调用租约。

use super::{Inner, LocalWorkerHost, WorkerReadiness, bounded_u32};
use crate::worker_host::WorkerFaultObservation;
use std::sync::{Arc, Weak};

/// 不延长连接生命周期的宿主观测句柄。
#[derive(Clone)]
pub struct WorkerHostObservation {
    host: Weak<Inner>,
    faults: WorkerFaultObservation,
}

impl WorkerHostObservation {
    /// 未认证、已断开或当下无法读取时省略，零只代表实测没有在途调用。
    pub fn active_calls(&self) -> Option<u32> {
        let host = self.host.upgrade()?;
        let state = host.state.try_lock().ok()?;
        if !state.authorized || *host.readiness.borrow() != WorkerReadiness::Ready {
            return None;
        }
        Some(bounded_u32(state.host.health().active_invocations))
    }

    pub fn fault_observation(&self) -> WorkerFaultObservation {
        self.faults.clone()
    }
}

impl LocalWorkerHost {
    pub fn health_observation(&self) -> WorkerHostObservation {
        WorkerHostObservation {
            host: Arc::downgrade(&self.rpc.0),
            faults: self.rpc.0.faults.clone(),
        }
    }
}
