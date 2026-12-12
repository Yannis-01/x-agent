use crate::{Auth, Response, SdkContract};
use core_wire::requests::session::SessionHistoryQuery;
use core_wire::responses::session::SessionHistoryResponse200;

/// `GET /session/history` — Get input history (timestamped prompts) for a project directory.
pub const SESSION_HISTORY: SdkContract = SdkContract::v2("session.history")
    .get("/session/history")
    .internal()
    .auth(Auth::scope("sessions:read"))
    .query::<SessionHistoryQuery>()
    .tags(&["session"])
    .summary("Get input history (timestamped prompts) for a project directory")
    .returns(Response::json::<SessionHistoryResponse200>(
        200,
        "SessionHistoryResponse",
        "History entries (newest first, current session prioritized)",
    ));
