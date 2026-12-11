use crate::{Auth, Response, SdkContract};
use core_wire::requests::perf::PerfHotspotsQuery;
use core_wire::responses::perf::PerfHotspotsResponse200;

/// `GET /perf/hotspots` — 查询性能热点。
pub const PERF_HOTSPOTS: SdkContract = SdkContract::v2("perf.hotspots")
    .get("/perf/hotspots")
    .internal()
    .auth(Auth::scope("perf:read"))
    .query::<PerfHotspotsQuery>()
    .tags(&["perf"])
    .summary("查询性能热点")
    .returns(Response::json::<PerfHotspotsResponse200>(
        200,
        "PerfHotspotsResponse",
        "性能热点列表",
    ));
