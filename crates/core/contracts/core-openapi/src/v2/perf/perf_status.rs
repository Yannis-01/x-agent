use crate::{Auth, Response, SdkContract};
use core_wire::responses::perf::PerfStatusResponse200;

/// `GET /perf/status` — 获取性能监控状态。
pub const PERF_STATUS: SdkContract = SdkContract::v2("perf.status")
    .get("/perf/status")
    .internal()
    .auth(Auth::scope("perf:read"))
    .tags(&["perf"])
    .summary("获取性能监控状态")
    .returns(Response::json::<PerfStatusResponse200>(
        200,
        "PerfStatusResponse",
        "性能监控状态",
    ));
