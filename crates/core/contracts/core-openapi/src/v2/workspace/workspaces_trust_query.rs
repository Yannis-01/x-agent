use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::workspace::WorkspacesTrustQuery;
use core_wire::responses::workspace::WorkspacesTrustQueryResponse200;

/// `GET /workspaces/trust` — 按目录查询工作目录的信任状态和安全风险。
pub const WORKSPACES_TRUST_QUERY: Contract = Contract {
    id: "workspaces.trust.query",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "TrustStateResponse",
    method: "GET",
    path: "/workspaces/trust",
    tags: &["workspace"],
    summary: "Query workspace trust by directory",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("workspaces:read"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::derived::<WorkspacesTrustQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "Trust state with risk detection results",
        schema: Some(Schema::derived::<WorkspacesTrustQueryResponse200>()),
    },
    capability: Capability {
        resource: "workspaces",
        action: "trust_query",
    },
};
