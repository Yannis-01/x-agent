use crate::{Auth, Response, SdkContract};
use core_wire::requests::workspace::WorkspacesListQuery;
use core_wire::responses::workspace::WorkspacesListResponse200;

pub const WORKSPACES_LIST: SdkContract = SdkContract::v2("workspaces.list")
    .get("/workspaces")
    .public()
    .auth(Auth::scope("workspaces:read"))
    .query::<WorkspacesListQuery>()
    .tags(&["workspace"])
    .summary("List workspaces")
    .returns(Response::json::<WorkspacesListResponse200>(
        200,
        "WorkspacePage",
        "Paged workspace list",
    ));
