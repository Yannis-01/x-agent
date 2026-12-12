use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::permission::PermissionRulesAddBody;
use core_wire::responses::permission::PermissionRulesAddResponse200;

pub const PERMISSION_RULES_ADD: SdkContract = SdkContract::v2("permission.rules.add")
    .post("/permission/rules")
    .public()
    .auth(Auth::scope("permissions:write"))
    .body(Body::required_json::<PermissionRulesAddBody>(
        "PermissionRuleAddRequest",
    ))
    .tags(&["permission"])
    .summary("Add a permission rule to a specific source")
    .returns(Response::json::<PermissionRulesAddResponse200>(
        200,
        "PermissionRuleAddResponse",
        "The added permission rule with metadata",
    ));
