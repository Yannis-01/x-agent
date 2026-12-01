use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::workspace::WorkspacesGetPath;
use core_wire::responses::workspace::WorkspacesGetResponse200;

pub const WORKSPACES_GET: Contract = Contract {
    id: "workspaces.get",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "Workspace",
    method: "GET",
    path: "/workspaces/{workspaceId}",
    tags: &["workspace"],
    summary: "Get workspace",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("workspaces:read"),
    },
    paramsSchema: Some(Schema::of::<WorkspacesGetPath>()),
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "Workspace details",
        schema: Some(Schema::of::<WorkspacesGetResponse200>()),
    },
    capability: Capability {
        resource: "workspaces",
        action: "get",
    },
};
