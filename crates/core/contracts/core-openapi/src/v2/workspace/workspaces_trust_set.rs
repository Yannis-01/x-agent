use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::workspace::WorkspacesTrustSetBody;
use core_wire::requests::workspace::WorkspacesTrustSetPath;
use core_wire::responses::workspace::WorkspacesTrustSetResponse200;

/// `POST /workspaces/{workspaceId}/trust` — Set workspace trust state (persist).
pub const WORKSPACES_TRUST_SET: SdkContract = SdkContract::v2("workspaces.trust.set")
    .post("/workspaces/{workspaceId}/trust")
    .internal()
    .auth(Auth::scope("workspaces:write"))
    .path_params::<WorkspacesTrustSetPath>()
    .body(Body::required_json::<WorkspacesTrustSetBody>(
        "SetTrustRequest",
    ))
    .tags(&["workspaces"])
    .capability("workspaces", "trust_set")
    .summary("Set workspace trust state (persist)")
    .returns(Response::json::<WorkspacesTrustSetResponse200>(
        200,
        "TrustStateResponse",
        "Updated trust state",
    ));
