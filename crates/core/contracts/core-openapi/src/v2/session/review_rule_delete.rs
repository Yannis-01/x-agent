use crate::{Auth, Response, SdkContract};
use core_wire::requests::session::ReviewRuleDeletePath;
use core_wire::responses::session::ReviewRuleDeleteResponse200;

/// `DELETE /session/{sessionID}/review-rules/{ruleSetId}` — Delete project review rule set.
pub const REVIEW_RULE_DELETE: SdkContract = SdkContract::v2("review.rule.delete")
    .delete("/session/{sessionID}/review-rules/{ruleSetId}")
    .internal()
    .auth(Auth::scope("sessions:write"))
    .path_params::<ReviewRuleDeletePath>()
    .tags(&["session"])
    .capability("session", "review_rule_delete")
    .summary("Delete project review rule set")
    .returns(Response::json::<ReviewRuleDeleteResponse200>(
        200,
        "ReviewRuleDeleteResponse200",
        "Deletion result",
    ));
