use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::workspace::WorkspacesTrustSetBody;
use core_wire::requests::workspace::WorkspacesTrustSetPath;
use core_wire::responses::workspace::WorkspacesTrustSetResponse200;

/// `POST /workspaces/{workspaceId}/trust` — Set workspace trust state (persist).
pub const WORKSPACES_TRUST_SET: Contract = Contract {
    id: "workspaces.trust.set",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<WorkspacesTrustSetBody>("SetTrustRequest", true),
    responseType: "TrustStateResponse",
    method: "POST",
    path: "/workspaces/{workspaceId}/trust",
    tags: &["workspaces"],
    summary: "Set workspace trust state (persist)",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("workspaces:write"),
    },
    paramsSchema: Some(Schema::derived::<WorkspacesTrustSetPath>()),
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "Updated trust state",
        schema: Some(Schema::derived::<WorkspacesTrustSetResponse200>()),
    },
    capability: Capability {
        resource: "workspaces",
        action: "trust_set",
    },
};
