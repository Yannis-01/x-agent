use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::component::ComponentEnableBody;
use core_wire::requests::component::ComponentEnableQuery;
use core_wire::responses::component::ComponentEnableResponse200;

/// `POST /components/enable` — Enable a component.
pub const COMPONENT_ENABLE: Contract = Contract {
    id: "component.enable",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<ComponentEnableBody>("ComponentEnableBody", true),
    responseType: "ComponentEnableResponse",
    method: "POST",
    path: "/components/enable",
    tags: &["component"],
    summary: "Enable a component",
    description: Some("启用指定组件（移除 disabled 标记）。"),
    auth: Auth {
        kind: "scope",
        scope: Some("market:write"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::derived::<ComponentEnableQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "操作结果",
        schema: Some(Schema::derived::<ComponentEnableResponse200>()),
    },
    capability: Capability {
        resource: "component",
        action: "enable",
    },
};
