use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::component::ComponentCheckQuery;
use core_wire::responses::component::ComponentCheckResponse200;

/// `GET /components/check` — Check and install built-in extension component updates.
pub const COMPONENT_CHECK: Contract = Contract {
    id: "component.check",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "ComponentCheckResponse",
    method: "GET",
    path: "/components/check",
    tags: &["component"],
    summary: "Check and install built-in extension component updates",
    description: Some(
        "执行组件自动检查流水线，返回安装结果供 TUI 生成 5 类通知（inner-deps 结果、market-deps 提示、auto-install 结果、合并失败、降级通知）",
    ),
    auth: Auth {
        kind: "scope",
        scope: Some("discovery:read"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::derived::<ComponentCheckQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "组件检查结果，包含全部安装成功/失败/手动/自动/内置扩展结果",
        schema: Some(Schema::derived::<ComponentCheckResponse200>()),
    },
    capability: Capability {
        resource: "component",
        action: "check",
    },
};
