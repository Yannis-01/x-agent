use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::review::ReviewLocalReviewBody;
use core_wire::requests::review::ReviewLocalReviewPath;
use core_wire::requests::review::ReviewLocalReviewQuery;
use core_wire::responses::review::ReviewLocalReviewResponse200;

/// `POST /session/{sessionID}/review` — Run local code review (async — returns reviewId immediately).
pub const REVIEW_LOCAL_REVIEW: SdkContract = SdkContract::v2("review.local_review")
    .post("/session/{sessionID}/review")
    .internal()
    .auth(Auth::scope("sessions:write"))
    .path_params::<ReviewLocalReviewPath>()
    .query::<ReviewLocalReviewQuery>()
    .body(Body::required_json::<ReviewLocalReviewBody>(
        "ReviewRequest",
    ))
    .tags(&["review"])
    .capability("session", "review")
    .summary("Run local code review (async — returns reviewId immediately)")
    .returns(Response::json::<ReviewLocalReviewResponse200>(
        200,
        "ReviewStartedResponse",
        "异步启动响应，包含 reviewId 用于后续订阅事件流和取消",
    ));
