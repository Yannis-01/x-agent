use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::responses::perf::PerfEnableResponse200;

/// `POST /perf/enable` — 开启性能监控。
pub const PERF_ENABLE: Contract = Contract {
    id: "perf.enable",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "PerfEnableResponse",
    method: "POST",
    path: "/perf/enable",
    tags: &["perf"],
    summary: "开启性能监控",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("perf:write"),
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "开启结果",
        schema: Some(Schema::derived::<PerfEnableResponse200>()),
    },
    capability: Capability {
        resource: "perf",
        action: "enable",
    },
};
