use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::component::ComponentDisableBody;
use core_wire::requests::component::ComponentDisableQuery;
use core_wire::responses::component::ComponentDisableResponse200;

/// `POST /components/disable` — Disable a component.
pub const COMPONENT_DISABLE: Contract = Contract {
    id: "component.disable",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<ComponentDisableBody>("ComponentDisableBody", true),
    responseType: "ComponentDisableResponse",
    method: "POST",
    path: "/components/disable",
    tags: &["component"],
    summary: "Disable a component",
    description: Some("禁用指定组件（写入 disabled 标记）。"),
    auth: Auth {
        kind: "scope",
        scope: Some("market:write"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::derived::<ComponentDisableQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "操作结果",
        schema: Some(Schema::derived::<ComponentDisableResponse200>()),
    },
    capability: Capability {
        resource: "component",
        action: "disable",
    },
};
