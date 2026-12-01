use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::permission::PermissionReplyBody;
use core_wire::requests::permission::PermissionReplyPath;
use core_wire::requests::permission::PermissionReplyQuery;
use core_wire::responses::permission::PermissionReplyResponse200;

pub const PERMISSION_REPLY: Contract = Contract {
    id: "permission.reply",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<PermissionReplyBody>("PermissionReplyRequest", true),
    responseType: "BooleanResponse",
    method: "POST",
    path: "/permission/{requestID}/reply",
    tags: &["permission"],
    summary: "Reply to permission",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("permissions:reply"),
    },
    paramsSchema: Some(Schema::of::<PermissionReplyPath>()),
    querySchema: Some(Schema::of::<PermissionReplyQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "Permission reply result",
        schema: Some(Schema::for_alias::<PermissionReplyResponse200, _>(
            core_wire::responses::instance::BooleanResponseSchema,
        )),
    },
    capability: Capability {
        resource: "permission",
        action: "reply",
    },
};
