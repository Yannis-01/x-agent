use crate::{Auth, Response, Schema, SdkContract};
use core_wire::requests::session::SessionTurnDiffSummaryPath;
use core_wire::requests::session::SessionTurnDiffSummaryQuery;
use core_wire::responses::session::SessionTurnDiffSummaryResponse200;

/// `GET /session/{sessionID}/turn-diffs/summary` — Get turn diff summaries (lightweight metadata without hunks).
pub const SESSION_TURN_DIFF_SUMMARY: SdkContract = SdkContract::v2("session.turnDiffSummary")
    .get("/session/{sessionID}/turn-diffs/summary")
    .internal()
    .auth(Auth::scope("sessions:read"))
    .path_params::<SessionTurnDiffSummaryPath>()
    .query::<SessionTurnDiffSummaryQuery>()
    .tags(&["session"])
    .capability("session", "turn_diff_summary")
    .summary("Get turn diff summaries (lightweight metadata without hunks)")
    .returns(Response::json_schema(
        200,
        "TurnDiffSummaryArray",
        "Array of turn diff summaries (no files/hunks)",
        Schema::for_alias::<SessionTurnDiffSummaryResponse200, _>(
            core_wire::responses::session::TurnDiffSummaryArraySchema,
        ),
    ));
