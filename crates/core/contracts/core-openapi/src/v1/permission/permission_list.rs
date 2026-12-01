use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::permission::PermissionListQuery;
use core_wire::responses::permission::PermissionListResponse200;

pub const PERMISSION_LIST: Contract = Contract {
    id: "permission.list",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "PermissionRequestArray",
    method: "GET",
    path: "/permission",
    tags: &["permission"],
    summary: "List permissions",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("permissions:read"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::of::<PermissionListQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "Pending permission request list",
        schema: Some(Schema::for_alias::<PermissionListResponse200, _>(
            core_wire::responses::permission::PermissionRequestArraySchema,
        )),
    },
    capability: Capability {
        resource: "permission",
        action: "list",
    },
};
