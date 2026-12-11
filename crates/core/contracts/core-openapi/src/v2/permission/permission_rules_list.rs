use crate::{Auth, Response, SdkContract};
use core_wire::requests::permission::PermissionRulesListQuery;
use core_wire::responses::permission::PermissionRulesListResponse200;

pub const PERMISSION_RULES_LIST: SdkContract = SdkContract::v2("permission.rules.list")
    .get("/permission/rules")
    .public()
    .auth(Auth::scope("permissions:read"))
    .query::<PermissionRulesListQuery>()
    .tags(&["permission"])
    .summary("List all permission rules from all sources")
    .returns(Response::json::<PermissionRulesListResponse200>(200, "PermissionRulesListResponse", "All permission rules from all settings sources, with per-rule metadata (source, editable, rawRuleString)"));
