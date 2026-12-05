use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::review::ReviewLocalReviewBody;
use core_wire::requests::review::ReviewLocalReviewPath;
use core_wire::requests::review::ReviewLocalReviewQuery;
use core_wire::responses::review::ReviewLocalReviewResponse200;

/// `POST /session/{sessionID}/review` — Run local code review (async — returns reviewId immediately).
pub const REVIEW_LOCAL_REVIEW: Contract = Contract {
    id: "review.local_review",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<ReviewLocalReviewBody>("ReviewRequest", true),
    responseType: "ReviewStartedResponse",
    method: "POST",
    path: "/session/{sessionID}/review",
    tags: &["review"],
    summary: "Run local code review (async — returns reviewId immediately)",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:write"),
    },
    paramsSchema: Some(Schema::derived::<ReviewLocalReviewPath>()),
    querySchema: Some(Schema::derived::<ReviewLocalReviewQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "异步启动响应，包含 reviewId 用于后续订阅事件流和取消",
        schema: Some(Schema::derived::<ReviewLocalReviewResponse200>()),
    },
    capability: Capability {
        resource: "session",
        action: "review",
    },
};
