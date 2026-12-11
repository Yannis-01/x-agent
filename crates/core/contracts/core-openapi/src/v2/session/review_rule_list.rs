use crate::{Auth, Response, SdkContract};
use core_wire::requests::session::ReviewRuleListPath;
use core_wire::requests::session::ReviewRuleListQuery;
use core_wire::responses::session::ReviewRuleListResponse200;

/// `GET /session/{sessionID}/review-rules` — List review rule sets.
pub const REVIEW_RULE_LIST: SdkContract = SdkContract::v2("review.rule.list")
    .get("/session/{sessionID}/review-rules")
    .internal()
    .auth(Auth::scope("sessions:read"))
    .path_params::<ReviewRuleListPath>()
    .query::<ReviewRuleListQuery>()
    .tags(&["session"])
    .capability("session", "review_rule_list")
    .summary("List review rule sets")
    .returns(Response::json::<ReviewRuleListResponse200>(
        200,
        "ReviewRuleListResponse200",
        "Rule set list",
    ));
