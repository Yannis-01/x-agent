use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::hooks::HooksListQuery;
use core_wire::responses::hooks::HooksListResponse200;

/// `GET /hooks` — 列出所有 hook 配置。
pub const HOOKS_LIST: Contract = Contract {
    id: "hooks.list",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "HookListResponse",
    method: "GET",
    path: "/hooks",
    tags: &["hooks"],
    summary: "列出所有 hook 配置",
    description: None,
    auth: Auth {
        kind: "root",
        scope: None,
    },
    paramsSchema: None,
    querySchema: Some(Schema::derived::<HooksListQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "Hook 列表",
        schema: Some(Schema::derived::<HooksListResponse200>()),
    },
    capability: Capability {
        resource: "hooks",
        action: "list",
    },
};
