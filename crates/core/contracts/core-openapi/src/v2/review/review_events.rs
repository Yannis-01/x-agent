use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::events::review::ReviewEventsEvent200TextEventStream;
use core_wire::requests::review::ReviewEventsPath;

/// `GET /session/{sessionID}/review/{reviewId}/events` — Subscribe to review progress SSE stream.
pub const REVIEW_EVENTS: Contract = Contract {
    id: "review.events",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "ReviewProgressEvent",
    method: "GET",
    path: "/session/{sessionID}/review/{reviewId}/events",
    tags: &["review"],
    summary: "Subscribe to review progress SSE stream",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:read"),
    },
    paramsSchema: Some(Schema::derived::<ReviewEventsPath>()),
    querySchema: None,
    response: Response {
        kind: "sse",
        status: 200,
        description: "Server-sent event stream: review progress events (worker started/activity/finished, merge, complete/cancel/fail)",
        schema: Some(Schema::derived::<ReviewEventsEvent200TextEventStream>()),
    },
    capability: Capability {
        resource: "session",
        action: "review",
    },
};
