use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::session::ReviewRuleCreateBody;
use core_wire::requests::session::ReviewRuleCreatePath;
use core_wire::responses::session::ReviewRuleCreateResponse200;

/// `POST /session/{sessionID}/review-rules` — Create review rules from spec file (runAgent LLM query).
pub const REVIEW_RULE_CREATE: SdkContract = SdkContract::v2("review.rule.create")
    .post("/session/{sessionID}/review-rules")
    .internal()
    .auth(Auth::scope("sessions:write"))
    .path_params::<ReviewRuleCreatePath>()
    .body(Body::required_json::<ReviewRuleCreateBody>(
        "ReviewRuleCreateBody",
    ))
    .tags(&["session"])
    .capability("session", "review_rule_create")
    .summary("Create review rules from spec file (runAgent LLM query)")
    .returns(Response::json::<ReviewRuleCreateResponse200>(
        200,
        "ReviewRuleCreateResponse200",
        "Creation result with ruleSetId and ruleCount",
    ));
