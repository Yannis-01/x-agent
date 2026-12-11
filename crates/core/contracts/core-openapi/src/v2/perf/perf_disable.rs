use crate::{Auth, Response, SdkContract};
use core_wire::responses::perf::PerfDisableResponse200;

/// `POST /perf/disable` — 关闭性能监控。
pub const PERF_DISABLE: SdkContract = SdkContract::v2("perf.disable")
    .post("/perf/disable")
    .internal()
    .auth(Auth::scope("perf:write"))
    .tags(&["perf"])
    .summary("关闭性能监控")
    .returns(Response::json::<PerfDisableResponse200>(
        200,
        "PerfDisableResponse",
        "关闭结果",
    ));
