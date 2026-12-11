use crate::{Auth, Body, Response, Schema, SdkContract};
use core_wire::requests::permission::PermissionRulesDeleteBody;
use core_wire::responses::permission::PermissionRulesDeleteResponse200;

pub const PERMISSION_RULES_DELETE: SdkContract = SdkContract::v2("permission.rules.delete")
    .delete("/permission/rules")
    .public()
    .auth(Auth::scope("permissions:write"))
    .body(Body::required_json::<PermissionRulesDeleteBody>(
        "PermissionRuleDeleteRequest",
    ))
    .tags(&["permission"])
    .summary("Delete a permission rule from a specific source")
    .returns(Response::json_schema(
        200,
        "BooleanResponse",
        "Whether the rule was successfully deleted",
        Schema::for_alias::<PermissionRulesDeleteResponse200, _>(
            core_wire::responses::instance::BooleanResponseSchema,
        ),
    ));
