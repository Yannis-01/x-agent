use crate::{Auth, Response, SdkContract};
use core_wire::requests::session::SessionWorkingTreeDiffPath;
use core_wire::requests::session::SessionWorkingTreeDiffQuery;
use core_wire::responses::session::SessionWorkingTreeDiffResponse200;

/// `GET /session/{sessionID}/working-tree-diff` — Get working tree diff (uncommitted changes with structured hunks).
pub const SESSION_WORKING_TREE_DIFF: SdkContract = SdkContract::v2("session.workingTreeDiff")
    .get("/session/{sessionID}/working-tree-diff")
    .internal()
    .auth(Auth::scope("sessions:read"))
    .path_params::<SessionWorkingTreeDiffPath>()
    .query::<SessionWorkingTreeDiffQuery>()
    .tags(&["session"])
    .capability("session", "working_tree_diff")
    .summary("Get working tree diff (uncommitted changes with structured hunks)")
    .returns(Response::json::<SessionWorkingTreeDiffResponse200>(
        200,
        "WorkingTreeDiffResponse",
        "Working tree diff with stats and structured hunks per file",
    ));
