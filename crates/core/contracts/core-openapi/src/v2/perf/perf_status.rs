use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::responses::perf::PerfStatusResponse200;

/// `GET /perf/status` — 获取性能监控状态。
pub const PERF_STATUS: Contract = Contract {
    id: "perf.status",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "PerfStatusResponse",
    method: "GET",
    path: "/perf/status",
    tags: &["perf"],
    summary: "获取性能监控状态",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("perf:read"),
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "性能监控状态",
        schema: Some(Schema::derived::<PerfStatusResponse200>()),
    },
    capability: Capability {
        resource: "perf",
        action: "status",
    },
};
