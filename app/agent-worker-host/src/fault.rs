//! 每个宿主实例保留一条固定分类的观测，传输内容不进入记录。

use serde::Serialize;
use std::{
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerFaultCode {
    InvocationFailed,
    HealthDegraded,
    HealthUnavailable,
    InvalidReply,
    InvocationTimeout,
    HealthTimeout,
    TransportUnavailable,
    HostAdapterFailed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerFaultOrigin {
    Host,
    Guest,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct WorkerFault {
    pub code: WorkerFaultCode,
    pub origin: WorkerFaultOrigin,
    pub observed_at_unix_seconds: u64,
}

#[derive(Clone, Default)]
pub struct WorkerFaultObservation(Arc<Mutex<Option<WorkerFault>>>);

impl WorkerFaultObservation {
    /// 只接收宿主选定的枚举，不接收任何来宾代码或错误正文。
    pub fn record(&self, code: WorkerFaultCode) {
        self.update(code, false);
    }

    /// 通用断连不得覆盖同一实例已确定的更具体故障。
    pub fn record_unattributed_disconnect(&self) {
        self.update(WorkerFaultCode::TransportUnavailable, true);
    }

    pub fn latest(&self) -> Option<WorkerFault> {
        *self.0.lock().ok()?
    }

    fn update(&self, code: WorkerFaultCode, only_if_empty: bool) {
        let Ok(mut fault) = self.0.lock() else {
            return;
        };
        if only_if_empty && fault.is_some() {
            return;
        }
        let Ok(elapsed) = SystemTime::now().duration_since(UNIX_EPOCH) else {
            return;
        };
        let origin = match code {
            WorkerFaultCode::InvocationFailed
            | WorkerFaultCode::HealthDegraded
            | WorkerFaultCode::HealthUnavailable => WorkerFaultOrigin::Guest,
            _ => WorkerFaultOrigin::Host,
        };
        *fault = Some(WorkerFault {
            code,
            origin,
            observed_at_unix_seconds: elapsed.as_secs(),
        });
    }
}
