use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::responses::update::UpdateCheckResponse200;

/// `GET /update/check` — 检查是否有新版本可用。
pub const UPDATE_CHECK: Contract = Contract {
    id: "update.check",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "UpdateCheckResponse",
    method: "GET",
    path: "/update/check",
    tags: &["update"],
    summary: "检查是否有新版本可用",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("update:read"),
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "版本更新检查结果（包含是否有更新、新包信息等）",
        schema: Some(Schema::derived::<UpdateCheckResponse200>()),
    },
    capability: Capability {
        resource: "update",
        action: "check",
    },
};
