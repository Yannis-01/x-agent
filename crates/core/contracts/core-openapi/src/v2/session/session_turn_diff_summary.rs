use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::session::SessionTurnDiffSummaryPath;
use core_wire::requests::session::SessionTurnDiffSummaryQuery;
use core_wire::responses::session::SessionTurnDiffSummaryResponse200;

/// `GET /session/{sessionID}/turn-diffs/summary` — Get turn diff summaries (lightweight metadata without hunks).
pub const SESSION_TURN_DIFF_SUMMARY: Contract = Contract {
    id: "session.turnDiffSummary",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "TurnDiffSummaryArray",
    method: "GET",
    path: "/session/{sessionID}/turn-diffs/summary",
    tags: &["session"],
    summary: "Get turn diff summaries (lightweight metadata without hunks)",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:read"),
    },
    paramsSchema: Some(Schema::derived::<SessionTurnDiffSummaryPath>()),
    querySchema: Some(Schema::derived::<SessionTurnDiffSummaryQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "Array of turn diff summaries (no files/hunks)",
        schema: Some(Schema::for_alias::<SessionTurnDiffSummaryResponse200, _>(
            core_wire::responses::session::TurnDiffSummaryArraySchema,
        )),
    },
    capability: Capability {
        resource: "session",
        action: "turn_diff_summary",
    },
};
