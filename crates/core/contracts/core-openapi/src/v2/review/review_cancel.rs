use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::review::ReviewCancelBody;
use core_wire::requests::review::ReviewCancelPath;
use core_wire::responses::review::ReviewCancelResponse200;

/// `POST /session/{sessionID}/review/{reviewId}/cancel` — Cancel a running review.
pub const REVIEW_CANCEL: SdkContract = SdkContract::v2("review.cancel")
    .post("/session/{sessionID}/review/{reviewId}/cancel")
    .internal()
    .auth(Auth::scope("sessions:write"))
    .path_params::<ReviewCancelPath>()
    .body(Body::required_json::<ReviewCancelBody>(
        "ReviewCancelRequest",
    ))
    .tags(&["review"])
    .capability("session", "review")
    .summary("Cancel a running review")
    .returns(Response::json::<ReviewCancelResponse200>(
        200,
        "ReviewCancelResponse",
        "取消结果",
    ));
