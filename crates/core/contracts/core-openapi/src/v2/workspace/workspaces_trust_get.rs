use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::workspace::WorkspacesTrustGetPath;
use core_wire::responses::workspace::WorkspacesTrustGetResponse200;

/// `GET /workspaces/{workspaceId}/trust` — Get workspace trust state and security risk assessment.
pub const WORKSPACES_TRUST_GET: Contract = Contract {
    id: "workspaces.trust.get",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "TrustStateResponse",
    method: "GET",
    path: "/workspaces/{workspaceId}/trust",
    tags: &["workspaces"],
    summary: "Get workspace trust state and security risk assessment",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("workspaces:read"),
    },
    paramsSchema: Some(Schema::derived::<WorkspacesTrustGetPath>()),
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "Trust state with 8 risk detection results",
        schema: Some(Schema::derived::<WorkspacesTrustGetResponse200>()),
    },
    capability: Capability {
        resource: "workspaces",
        action: "trust_get",
    },
};
