use crate::{Auth, Response, SdkContract};
use core_wire::requests::workspace::WorkspacesTrustQuery;
use core_wire::responses::workspace::WorkspacesTrustQueryResponse200;

/// `GET /workspaces/trust` — 按目录查询工作目录的信任状态和安全风险。
pub const WORKSPACES_TRUST_QUERY: SdkContract = SdkContract::v2("workspaces.trust.query")
    .get("/workspaces/trust")
    .public()
    .auth(Auth::scope("workspaces:read"))
    .query::<WorkspacesTrustQuery>()
    .tags(&["workspace"])
    .capability("workspaces", "trust_query")
    .summary("Query workspace trust by directory")
    .returns(Response::json::<WorkspacesTrustQueryResponse200>(
        200,
        "TrustStateResponse",
        "Trust state with risk detection results",
    ));
