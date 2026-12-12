use crate::{Auth, Response, Schema, SdkContract};
use core_wire::requests::session::SessionTurnDiffsPath;
use core_wire::requests::session::SessionTurnDiffsQuery;
use core_wire::responses::session::SessionTurnDiffsResponse200;

pub const SESSION_TURN_DIFFS: SdkContract = SdkContract::v2("session.turnDiffs")
    .get("/session/{sessionID}/turn-diffs")
    .public()
    .auth(Auth::scope("sessions:read"))
    .path_params::<SessionTurnDiffsPath>()
    .query::<SessionTurnDiffsQuery>()
    .tags(&["session"])
    .capability("session", "turn_diffs")
    .summary("Get turn-based diffs from session message history (with optional range)")
    .returns(Response::json_schema(
        200,
        "TurnDiffArray",
        "Array of turn diffs grouped by user prompt turns",
        Schema::for_alias::<SessionTurnDiffsResponse200, _>(
            core_wire::responses::session::TurnDiffArraySchema,
        ),
    ));
