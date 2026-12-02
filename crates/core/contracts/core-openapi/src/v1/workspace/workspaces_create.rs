use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::workspace::WorkspacesCreateBody;
use core_wire::responses::workspace::WorkspacesCreateResponse200;

pub const WORKSPACES_CREATE: Contract = Contract {
    id: "workspaces.create",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<WorkspacesCreateBody>("WorkspaceCreateRequest", true),
    responseType: "Workspace",
    method: "POST",
    path: "/workspaces",
    tags: &["workspace"],
    summary: "Create workspace",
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
        description: "Created workspace",
        schema: Some(Schema::of::<WorkspacesCreateResponse200>()),
    },
    capability: Capability {
        resource: "workspaces",
        action: "create",
    },
};
