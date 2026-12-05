use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::session::ReviewRuleListPath;
use core_wire::requests::session::ReviewRuleListQuery;
use core_wire::responses::session::ReviewRuleListResponse200;

/// `GET /session/{sessionID}/review-rules` — List review rule sets.
pub const REVIEW_RULE_LIST: Contract = Contract {
    id: "review.rule.list",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "ReviewRuleListResponse200",
    method: "GET",
    path: "/session/{sessionID}/review-rules",
    tags: &["session"],
    summary: "List review rule sets",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:read"),
    },
    paramsSchema: Some(Schema::derived::<ReviewRuleListPath>()),
    querySchema: Some(Schema::derived::<ReviewRuleListQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "Rule set list",
        schema: Some(Schema::derived::<ReviewRuleListResponse200>()),
    },
    capability: Capability {
        resource: "session",
        action: "review_rule_list",
    },
};
