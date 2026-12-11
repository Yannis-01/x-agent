use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::responses::update::VersionAccessCheckResponse;

/// `GET /update/check-version-access` — 版本准入校验（TUI 登录成功后调用）。
pub const UPDATE_CHECK_VERSION_ACCESS: Contract = Contract {
    id: "update.checkVersionAccess",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "VersionAccessCheckResponse",
    method: "GET",
    path: "/update/check-version-access",
    tags: &["update"],
    summary: "版本准入校验（TUI 登录成功后调用）",
    description: Some(
        "返回当前版本是否允许使用。allowed=false 时返回 fallback_package（回退包信息含下载链接）。含灰度覆盖判定。",
    ),
    auth: Auth {
        kind: "scope",
        scope: Some("update:read"),
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "版本准入校验结果",
        schema: Some(Schema::of::<VersionAccessCheckResponse>()),
    },
    capability: Capability {
        resource: "update",
        action: "check_version_access",
    },
};
