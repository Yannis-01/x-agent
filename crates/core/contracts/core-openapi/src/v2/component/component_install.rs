use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::component::ComponentInstallBody;
use core_wire::requests::component::ComponentInstallQuery;
use core_wire::responses::component::ComponentInstallResponse200;

/// `POST /components/install` — Batch install/upgrade/downgrade components.
pub const COMPONENT_INSTALL: Contract = Contract {
    id: "component.install",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<ComponentInstallBody>("ComponentInstallBody", true),
    responseType: "ComponentInstallResponse",
    method: "POST",
    path: "/components/install",
    tags: &["component"],
    summary: "Batch install/upgrade/downgrade components",
    description: Some(
        "根据声明的版本约束和目标版本，批量执行组件安装/升级/降级操作。支持 5 类组件。",
    ),
    auth: Auth {
        kind: "scope",
        scope: Some("market:write"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::derived::<ComponentInstallQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "安装结果（每个组件的成功/失败）",
        schema: Some(Schema::derived::<ComponentInstallResponse200>()),
    },
    capability: Capability {
        resource: "component",
        action: "install",
    },
};
