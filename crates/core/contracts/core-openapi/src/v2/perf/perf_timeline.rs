use crate::{Auth, Response, SdkContract};
use core_wire::requests::perf::PerfTimelineQuery;
use core_wire::responses::perf::PerfTimelineResponse200;

/// `GET /perf/timeline` — 查询性能事件时间线。
pub const PERF_TIMELINE: SdkContract = SdkContract::v2("perf.timeline")
    .get("/perf/timeline")
    .internal()
    .auth(Auth::scope("perf:read"))
    .query::<PerfTimelineQuery>()
    .tags(&["perf"])
    .summary("查询性能事件时间线")
    .returns(Response::json::<PerfTimelineResponse200>(
        200,
        "PerfTimelineResponse",
        "性能事件时间线",
    ));
