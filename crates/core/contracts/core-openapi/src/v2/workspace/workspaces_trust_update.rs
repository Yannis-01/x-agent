use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::workspace::WorkspacesTrustUpdateBody;
use core_wire::responses::workspace::WorkspacesTrustUpdateResponse200;

/// `POST /workspaces/trust` — 按目录设置工作目录的信任状态，不触发其他模块的副作用。
pub const WORKSPACES_TRUST_UPDATE: Contract = Contract {
    id: "workspaces.trust.update",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<WorkspacesTrustUpdateBody>(
        "WorkspaceTrustUpdateRequest",
        true,
    ),
    responseType: "TrustStateResponse",
    method: "POST",
    path: "/workspaces/trust",
    tags: &["workspace"],
    summary: "Set workspace trust by directory",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("workspaces:write"),
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "Updated trust state",
        schema: Some(Schema::derived::<WorkspacesTrustUpdateResponse200>()),
    },
    capability: Capability {
        resource: "workspaces",
        action: "trust_update",
    },
};
