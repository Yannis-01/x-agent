use crate::{Auth, Response, SdkContract};
use core_wire::responses::perf::PerfEnableResponse200;

/// `POST /perf/enable` — 开启性能监控。
pub const PERF_ENABLE: SdkContract = SdkContract::v2("perf.enable")
    .post("/perf/enable")
    .internal()
    .auth(Auth::scope("perf:write"))
    .tags(&["perf"])
    .summary("开启性能监控")
    .returns(Response::json::<PerfEnableResponse200>(
        200,
        "PerfEnableResponse",
        "开启结果",
    ));
