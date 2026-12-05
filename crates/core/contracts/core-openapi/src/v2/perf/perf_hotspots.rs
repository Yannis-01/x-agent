use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::perf::PerfHotspotsQuery;
use core_wire::responses::perf::PerfHotspotsResponse200;

/// `GET /perf/hotspots` — 查询性能热点。
pub const PERF_HOTSPOTS: Contract = Contract {
    id: "perf.hotspots",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "PerfHotspotsResponse",
    method: "GET",
    path: "/perf/hotspots",
    tags: &["perf"],
    summary: "查询性能热点",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("perf:read"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::derived::<PerfHotspotsQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "性能热点列表",
        schema: Some(Schema::derived::<PerfHotspotsResponse200>()),
    },
    capability: Capability {
        resource: "perf",
        action: "hotspots",
    },
};
