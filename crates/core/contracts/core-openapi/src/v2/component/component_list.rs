use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::component::ComponentListQuery;
use core_wire::responses::component::ComponentListResponse200;

/// `GET /components` — List all component declarations with installation status.
pub const COMPONENT_LIST: Contract = Contract {
    id: "component.list",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "ComponentListResponse",
    method: "GET",
    path: "/components",
    tags: &["component"],
    summary: "List all component declarations with installation status",
    description: Some(
        "加载 market-deps + inner-deps 声明，对比已安装版本和市场最新版本，返回 5 类组件（skill/command/mcp/agent/plugin）的状态列表。",
    ),
    auth: Auth {
        kind: "scope",
        scope: Some("discovery:read"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::derived::<ComponentListQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "组件状态列表",
        schema: Some(Schema::derived::<ComponentListResponse200>()),
    },
    capability: Capability {
        resource: "component",
        action: "list",
    },
};
