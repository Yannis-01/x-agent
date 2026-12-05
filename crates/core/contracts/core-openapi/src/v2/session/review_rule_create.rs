use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::session::ReviewRuleCreateBody;
use core_wire::requests::session::ReviewRuleCreatePath;
use core_wire::responses::session::ReviewRuleCreateResponse200;

/// `POST /session/{sessionID}/review-rules` — Create review rules from spec file (runAgent LLM query).
pub const REVIEW_RULE_CREATE: Contract = Contract {
    id: "review.rule.create",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<ReviewRuleCreateBody>("ReviewRuleCreateBody", true),
    responseType: "ReviewRuleCreateResponse200",
    method: "POST",
    path: "/session/{sessionID}/review-rules",
    tags: &["session"],
    summary: "Create review rules from spec file (runAgent LLM query)",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:write"),
    },
    paramsSchema: Some(Schema::derived::<ReviewRuleCreatePath>()),
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "Creation result with ruleSetId and ruleCount",
        schema: Some(Schema::derived::<ReviewRuleCreateResponse200>()),
    },
    capability: Capability {
        resource: "session",
        action: "review_rule_create",
    },
};
