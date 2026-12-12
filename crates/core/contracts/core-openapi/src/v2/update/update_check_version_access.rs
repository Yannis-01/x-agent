use crate::{Auth, Response, SdkContract};
use core_wire::responses::update::VersionAccessCheckResponse;

/// `GET /update/check-version-access` — 版本准入校验（TUI 登录成功后调用）。
pub const UPDATE_CHECK_VERSION_ACCESS: SdkContract = SdkContract::v2("update.checkVersionAccess")
    .get("/update/check-version-access")
    .public()
    .auth(Auth::scope("update:read"))
    .tags(&["update"])
    .capability("update", "check_version_access")
    .summary("版本准入校验（TUI 登录成功后调用）")
    .description("返回当前版本是否允许使用。allowed=false 时返回 fallback_package（回退包信息含下载链接）。含灰度覆盖判定。")
    .returns(Response::json::<VersionAccessCheckResponse>(200, "VersionAccessCheckResponse", "版本准入校验结果"));
