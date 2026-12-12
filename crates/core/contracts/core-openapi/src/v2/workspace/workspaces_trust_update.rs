use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::workspace::WorkspacesTrustUpdateBody;
use core_wire::responses::workspace::WorkspacesTrustUpdateResponse200;

/// `POST /workspaces/trust` — 按目录设置工作目录的信任状态，不触发其他模块的副作用。
pub const WORKSPACES_TRUST_UPDATE: SdkContract = SdkContract::v2("workspaces.trust.update")
    .post("/workspaces/trust")
    .public()
    .auth(Auth::scope("workspaces:write"))
    .body(Body::required_json::<WorkspacesTrustUpdateBody>(
        "WorkspaceTrustUpdateRequest",
    ))
    .tags(&["workspace"])
    .capability("workspaces", "trust_update")
    .summary("Set workspace trust by directory")
    .returns(Response::json::<WorkspacesTrustUpdateResponse200>(
        200,
        "TrustStateResponse",
        "Updated trust state",
    ));
