use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::workspace::WorkspacesCreateBody;
use core_wire::responses::workspace::WorkspacesCreateResponse200;

pub const WORKSPACES_CREATE: SdkContract = SdkContract::v2("workspaces.create")
    .post("/workspaces")
    .public()
    .auth(Auth::scope("workspaces:write"))
    .body(Body::required_json::<WorkspacesCreateBody>(
        "WorkspaceCreateRequest",
    ))
    .tags(&["workspace"])
    .summary("Create workspace")
    .returns(Response::json::<WorkspacesCreateResponse200>(
        200,
        "Workspace",
        "Created workspace",
    ));
