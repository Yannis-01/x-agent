use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::responses::permission::PermissionBlacklistResponse200;

/// `GET /permission/blacklist` — 获取企业脱敏黑名单。
pub const PERMISSION_BLACKLIST: Contract = Contract {
    id: "permission.blacklist",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "BlacklistResponse",
    method: "GET",
    path: "/permission/blacklist",
    tags: &["permission"],
    summary: "获取企业脱敏黑名单",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("permissions:read"),
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "hosts 为 URL 黑名单 host 列表，files 为文件名黑名单子串列表",
        schema: Some(Schema::derived::<PermissionBlacklistResponse200>()),
    },
    capability: Capability {
        resource: "permission",
        action: "blacklist",
    },
};
