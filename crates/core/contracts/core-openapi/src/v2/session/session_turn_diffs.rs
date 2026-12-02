use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::session::SessionTurnDiffsPath;
use core_wire::requests::session::SessionTurnDiffsQuery;
use core_wire::responses::session::SessionTurnDiffsResponse200;

pub const SESSION_TURN_DIFFS: Contract = Contract {
    id: "session.turnDiffs",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "TurnDiffArray",
    method: "GET",
    path: "/session/{sessionID}/turn-diffs",
    tags: &["session"],
    summary: "Get turn-based diffs from session message history (with optional range)",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:read"),
    },
    paramsSchema: Some(Schema::of::<SessionTurnDiffsPath>()),
    querySchema: Some(Schema::of::<SessionTurnDiffsQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "Array of turn diffs grouped by user prompt turns",
        schema: Some(Schema::for_alias::<SessionTurnDiffsResponse200, _>(
            core_wire::responses::session::TurnDiffArraySchema,
        )),
    },
    capability: Capability {
        resource: "session",
        action: "turn_diffs",
    },
};
