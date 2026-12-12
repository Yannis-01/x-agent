use crate::{Auth, Response, SdkContract};
use core_wire::requests::workspace::WorkspacesGetPath;
use core_wire::responses::workspace::WorkspacesGetResponse200;

pub const WORKSPACES_GET: SdkContract = SdkContract::v2("workspaces.get")
    .get("/workspaces/{workspaceId}")
    .public()
    .auth(Auth::scope("workspaces:read"))
    .path_params::<WorkspacesGetPath>()
    .tags(&["workspace"])
    .summary("Get workspace")
    .returns(Response::json::<WorkspacesGetResponse200>(
        200,
        "Workspace",
        "Workspace details",
    ));
