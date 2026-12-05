use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::feedback::FeedbackGetDataQuery;
use core_wire::responses::feedback::FeedbackGetDataResponse200;

/// `GET /feedback` — Get feedback data for client (env info + log zip + URL constants).
pub const FEEDBACK_GET_DATA: Contract = Contract {
    id: "feedback.getData",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "FeedbackResponse",
    method: "GET",
    path: "/feedback",
    tags: &["feedback"],
    summary: "Get feedback data for client (env info + log zip + URL constants)",
    description: Some(
        "Returns all server-side data the client needs to handle 12345 feedback: environment info, log zip, and feedback URL constants.",
    ),
    auth: Auth {
        kind: "scope",
        scope: Some("feedback:read"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::derived::<FeedbackGetDataQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "Feedback data for client (or in-stream error body with stream_error=true)",
        schema: Some(Schema::derived::<FeedbackGetDataResponse200>()),
    },
    capability: Capability {
        resource: "feedback",
        action: "getData",
    },
};
