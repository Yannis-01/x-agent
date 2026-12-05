use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::session::ReviewRuleDeletePath;
use core_wire::responses::session::ReviewRuleDeleteResponse200;

/// `DELETE /session/{sessionID}/review-rules/{ruleSetId}` — Delete project review rule set.
pub const REVIEW_RULE_DELETE: Contract = Contract {
    id: "review.rule.delete",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "ReviewRuleDeleteResponse200",
    method: "DELETE",
    path: "/session/{sessionID}/review-rules/{ruleSetId}",
    tags: &["session"],
    summary: "Delete project review rule set",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:write"),
    },
    paramsSchema: Some(Schema::derived::<ReviewRuleDeletePath>()),
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "Deletion result",
        schema: Some(Schema::derived::<ReviewRuleDeleteResponse200>()),
    },
    capability: Capability {
        resource: "session",
        action: "review_rule_delete",
    },
};
