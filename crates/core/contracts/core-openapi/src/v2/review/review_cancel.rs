use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::review::ReviewCancelBody;
use core_wire::requests::review::ReviewCancelPath;
use core_wire::responses::review::ReviewCancelResponse200;

/// `POST /session/{sessionID}/review/{reviewId}/cancel` — Cancel a running review.
pub const REVIEW_CANCEL: Contract = Contract {
    id: "review.cancel",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<ReviewCancelBody>("ReviewCancelRequest", true),
    responseType: "ReviewCancelResponse",
    method: "POST",
    path: "/session/{sessionID}/review/{reviewId}/cancel",
    tags: &["review"],
    summary: "Cancel a running review",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:write"),
    },
    paramsSchema: Some(Schema::derived::<ReviewCancelPath>()),
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "取消结果",
        schema: Some(Schema::derived::<ReviewCancelResponse200>()),
    },
    capability: Capability {
        resource: "session",
        action: "review",
    },
};
