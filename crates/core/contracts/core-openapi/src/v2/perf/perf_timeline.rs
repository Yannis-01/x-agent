use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::perf::PerfTimelineQuery;
use core_wire::responses::perf::PerfTimelineResponse200;

/// `GET /perf/timeline` — 查询性能事件时间线。
pub const PERF_TIMELINE: Contract = Contract {
    id: "perf.timeline",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "PerfTimelineResponse",
    method: "GET",
    path: "/perf/timeline",
    tags: &["perf"],
    summary: "查询性能事件时间线",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("perf:read"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::derived::<PerfTimelineQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "性能事件时间线",
        schema: Some(Schema::derived::<PerfTimelineResponse200>()),
    },
    capability: Capability {
        resource: "perf",
        action: "timeline",
    },
};
