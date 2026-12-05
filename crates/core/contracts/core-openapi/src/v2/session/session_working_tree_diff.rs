use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::session::SessionWorkingTreeDiffPath;
use core_wire::requests::session::SessionWorkingTreeDiffQuery;
use core_wire::responses::session::SessionWorkingTreeDiffResponse200;

/// `GET /session/{sessionID}/working-tree-diff` — Get working tree diff (uncommitted changes with structured hunks).
pub const SESSION_WORKING_TREE_DIFF: Contract = Contract {
    id: "session.workingTreeDiff",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "WorkingTreeDiffResponse",
    method: "GET",
    path: "/session/{sessionID}/working-tree-diff",
    tags: &["session"],
    summary: "Get working tree diff (uncommitted changes with structured hunks)",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:read"),
    },
    paramsSchema: Some(Schema::derived::<SessionWorkingTreeDiffPath>()),
    querySchema: Some(Schema::derived::<SessionWorkingTreeDiffQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "Working tree diff with stats and structured hunks per file",
        schema: Some(Schema::derived::<SessionWorkingTreeDiffResponse200>()),
    },
    capability: Capability {
        resource: "session",
        action: "working_tree_diff",
    },
};
