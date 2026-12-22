use crate::{Auth, Body, Response, Schema, SdkContract};
use core_wire::requests::permission::PermissionReplyBody;
use core_wire::requests::permission::PermissionReplyPath;
use core_wire::requests::permission::PermissionReplyQuery;
use core_wire::responses::permission::PermissionReplyResponse200;

pub const PERMISSION_REPLY: SdkContract = SdkContract::v1("permission.reply")
    .post("/permission/{requestID}/reply")
    .public()
    .auth(Auth::scope("permissions:reply"))
    .path_params::<PermissionReplyPath>()
    .query::<PermissionReplyQuery>()
    .body(Body::required_json::<PermissionReplyBody>(
        "PermissionReplyRequest",
    ))
    .tags(&["permission"])
    .summary("Reply to permission (idempotent: replying to a missing or already handled request returns true)")
    .returns(Response::json_schema(
        200,
        "BooleanResponse",
        "Permission reply result",
        Schema::for_alias::<PermissionReplyResponse200, _>(
            core_wire::responses::instance::BooleanResponseSchema,
        ),
    ));
