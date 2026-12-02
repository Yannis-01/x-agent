use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::permission::PermissionRulesListQuery;
use core_wire::responses::permission::PermissionRulesListResponse200;

pub const PERMISSION_RULES_LIST: Contract = Contract {
    id: "permission.rules.list",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "PermissionRulesListResponse",
    method: "GET",
    path: "/permission/rules",
    tags: &["permission"],
    summary: "List all permission rules from all sources",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("permissions:read"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::of::<PermissionRulesListQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "All permission rules from all settings sources, with per-rule metadata (source, editable, rawRuleString)",
        schema: Some(Schema::of::<PermissionRulesListResponse200>()),
    },
    capability: Capability {
        resource: "permission",
        action: "rules.list",
    },
};
