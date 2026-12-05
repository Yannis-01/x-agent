use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::update::UpdateInstallBody;
use core_wire::responses::update::UpdateInstallResponse200;

/// `POST /update/install` — 启动安装器（安装会替换当前进程，普通 JSON 响应）。
pub const UPDATE_INSTALL: Contract = Contract {
    id: "update.install",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<UpdateInstallBody>("UpdateInstallRequest", true),
    responseType: "UpdateInstallResponse",
    method: "POST",
    path: "/update/install",
    tags: &["update"],
    summary: "启动安装器（安装会替换当前进程，普通 JSON 响应）",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("update:write"),
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "安装器启动结果（success/message/should_exit）",
        schema: Some(Schema::derived::<UpdateInstallResponse200>()),
    },
    capability: Capability {
        resource: "update",
        action: "install",
    },
};
