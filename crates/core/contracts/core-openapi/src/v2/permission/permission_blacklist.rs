use crate::{Auth, Response, SdkContract};
use core_wire::responses::permission::PermissionBlacklistResponse200;

/// `GET /permission/blacklist` — 获取企业脱敏黑名单。
pub const PERMISSION_BLACKLIST: SdkContract = SdkContract::v2("permission.blacklist")
    .get("/permission/blacklist")
    .internal()
    .auth(Auth::scope("permissions:read"))
    .tags(&["permission"])
    .summary("获取企业脱敏黑名单")
    .returns(Response::json::<PermissionBlacklistResponse200>(
        200,
        "BlacklistResponse",
        "hosts 为 URL 黑名单 host 列表，files 为文件名黑名单子串列表",
    ));
