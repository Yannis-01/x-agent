use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::permission::PermissionRulesAddBody;
use core_wire::responses::permission::PermissionRulesAddResponse200;

pub const PERMISSION_RULES_ADD: Contract = Contract {
    id: "permission.rules.add",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<PermissionRulesAddBody>("PermissionRuleAddRequest", true),
    responseType: "PermissionRuleAddResponse",
    method: "POST",
    path: "/permission/rules",
    tags: &["permission"],
    summary: "Add a permission rule to a specific source",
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
        description: "The added permission rule with metadata",
        schema: Some(Schema::of::<PermissionRulesAddResponse200>()),
    },
    capability: Capability {
        resource: "permission",
        action: "rules.add",
    },
};
