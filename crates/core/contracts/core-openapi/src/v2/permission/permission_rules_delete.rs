use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::permission::PermissionRulesDeleteBody;
use core_wire::responses::permission::PermissionRulesDeleteResponse200;

pub const PERMISSION_RULES_DELETE: Contract = Contract {
    id: "permission.rules.delete",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<PermissionRulesDeleteBody>(
        "PermissionRuleDeleteRequest",
        true,
    ),
    responseType: "BooleanResponse",
    method: "DELETE",
    path: "/permission/rules",
    tags: &["permission"],
    summary: "Delete a permission rule from a specific source",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("permissions:write"),
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "Whether the rule was successfully deleted",
        schema: Some(Schema::for_alias::<PermissionRulesDeleteResponse200, _>(
            core_wire::responses::instance::BooleanResponseSchema,
        )),
    },
    capability: Capability {
        resource: "permission",
        action: "rules.delete",
    },
};
