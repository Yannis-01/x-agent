use crate::{Auth, Response, Schema, SdkContract};
use core_wire::requests::permission::PermissionListQuery;
use core_wire::responses::permission::PermissionListResponse200;

pub const PERMISSION_LIST: SdkContract = SdkContract::v2("permission.list")
    .get("/permission")
    .public()
    .auth(Auth::scope("permissions:read"))
    .query::<PermissionListQuery>()
    .tags(&["permission"])
    .summary("List permissions")
    .returns(Response::json_schema(
        200,
        "PermissionRequestArray",
        "Pending permission request list",
        Schema::for_alias::<PermissionListResponse200, _>(
            core_wire::responses::permission::PermissionRequestArraySchema,
        ),
    ));
