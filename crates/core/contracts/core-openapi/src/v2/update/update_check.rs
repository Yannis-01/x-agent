use crate::{Auth, Response, SdkContract};
use core_wire::responses::update::UpdateCheckResponse200;

/// `GET /update/check` — 检查是否有新版本可用。
pub const UPDATE_CHECK: SdkContract = SdkContract::v2("update.check")
    .get("/update/check")
    .internal()
    .auth(Auth::scope("update:read"))
    .tags(&["update"])
    .summary("检查是否有新版本可用")
    .returns(Response::json::<UpdateCheckResponse200>(
        200,
        "UpdateCheckResponse",
        "版本更新检查结果（包含是否有更新、新包信息等）",
    ));
