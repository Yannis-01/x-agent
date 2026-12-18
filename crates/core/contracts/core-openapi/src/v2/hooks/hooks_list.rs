use crate::{Auth, Response, SdkContract};
use core_wire::requests::hooks::HooksListQuery;
use core_wire::responses::hooks::HooksListResponse200;

/// `GET /hooks` — 列出所有 hook 配置。
pub const HOOKS_LIST: SdkContract = SdkContract::v2("hooks.list")
    .get("/hooks")
    .internal()
    .auth(Auth::scope("discovery:read"))
    .query::<HooksListQuery>()
    .tags(&["hooks"])
    .summary("列出所有 hook 配置")
    .returns(Response::json::<HooksListResponse200>(
        200,
        "HookListResponse",
        "Hook 列表",
    ));
