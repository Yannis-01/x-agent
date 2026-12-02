use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::workspace::WorkspacesListQuery;
use core_wire::responses::workspace::WorkspacesListResponse200;

pub const WORKSPACES_LIST: Contract = Contract {
    id: "workspaces.list",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "WorkspacePage",
    method: "GET",
    path: "/workspaces",
    tags: &["workspace"],
    summary: "List workspaces",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("workspaces:read"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::of::<WorkspacesListQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "Paged workspace list",
        schema: Some(Schema::of::<WorkspacesListResponse200>()),
    },
    capability: Capability {
        resource: "workspaces",
        action: "list",
    },
};
