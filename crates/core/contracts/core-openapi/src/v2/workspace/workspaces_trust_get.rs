use crate::{Auth, Response, SdkContract};
use core_wire::requests::workspace::WorkspacesTrustGetPath;
use core_wire::responses::workspace::WorkspacesTrustGetResponse200;

/// `GET /workspaces/{workspaceId}/trust` — Get workspace trust state and security risk assessment.
pub const WORKSPACES_TRUST_GET: SdkContract = SdkContract::v2("workspaces.trust.get")
    .get("/workspaces/{workspaceId}/trust")
    .internal()
    .auth(Auth::scope("workspaces:read"))
    .path_params::<WorkspacesTrustGetPath>()
    .tags(&["workspaces"])
    .capability("workspaces", "trust_get")
    .summary("Get workspace trust state and security risk assessment")
    .returns(Response::json::<WorkspacesTrustGetResponse200>(
        200,
        "TrustStateResponse",
        "Trust state with 8 risk detection results",
    ));
