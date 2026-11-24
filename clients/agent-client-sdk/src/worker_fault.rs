//! 最近一次 Worker 故障的脱敏协议模型。

use serde::{Deserialize, Serialize};

/// 故障归属于外层报告中的当前选版。时间由宿主记录。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerFault {
    pub code: WorkerFaultCode,
    pub origin: WorkerFaultOrigin,
    pub observed_at_unix_seconds: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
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

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerFaultOrigin {
    Host,
    Guest,
}

impl WorkerFault {
    pub(crate) fn matches_origin(self) -> bool {
        let origin = match self.code {
            WorkerFaultCode::InvocationFailed
            | WorkerFaultCode::HealthDegraded
            | WorkerFaultCode::HealthUnavailable => WorkerFaultOrigin::Guest,
            WorkerFaultCode::InvalidReply
            | WorkerFaultCode::InvocationTimeout
            | WorkerFaultCode::HealthTimeout
            | WorkerFaultCode::TransportUnavailable
            | WorkerFaultCode::HostAdapterFailed => WorkerFaultOrigin::Host,
        };
        self.origin == origin
    }
}
