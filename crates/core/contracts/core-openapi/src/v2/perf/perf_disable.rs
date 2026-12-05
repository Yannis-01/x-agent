use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::responses::perf::PerfDisableResponse200;

/// `POST /perf/disable` — 关闭性能监控。
pub const PERF_DISABLE: Contract = Contract {
    id: "perf.disable",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "PerfDisableResponse",
    method: "POST",
    path: "/perf/disable",
    tags: &["perf"],
    summary: "关闭性能监控",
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
        description: "关闭结果",
        schema: Some(Schema::derived::<PerfDisableResponse200>()),
    },
    capability: Capability {
        resource: "perf",
        action: "disable",
    },
};
