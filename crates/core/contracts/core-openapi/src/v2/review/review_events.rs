use crate::{Auth, Response, SdkContract};
use core_wire::events::review::ReviewEventsEvent200TextEventStream;
use core_wire::requests::review::ReviewEventsPath;

/// `GET /session/{sessionID}/review/{reviewId}/events` — Subscribe to review progress SSE stream.
pub const REVIEW_EVENTS: SdkContract = SdkContract::v2("review.events")
    .get("/session/{sessionID}/review/{reviewId}/events")
    .internal()
    .auth(Auth::scope("sessions:read"))
    .path_params::<ReviewEventsPath>()
    .tags(&["review"])
    .capability("session", "review")
    .summary("Subscribe to review progress SSE stream")
    .returns(Response::sse::<ReviewEventsEvent200TextEventStream>(200, "ReviewProgressEvent", "Server-sent event stream: review progress events (worker started/activity/finished, merge, complete/cancel/fail)"));
