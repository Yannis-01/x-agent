use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::question::QuestionListQuery;
use core_wire::responses::question::QuestionListResponse200;

pub const QUESTION_LIST: Contract = Contract {
    id: "question.list",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "QuestionRequestArray",
    method: "GET",
    path: "/question",
    tags: &["question"],
    summary: "List pending questions",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("questions:read"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::of::<QuestionListQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "Pending question requests",
        schema: Some(Schema::for_alias::<QuestionListResponse200, _>(
            core_wire::responses::question::QuestionRequestArraySchema,
        )),
    },
    capability: Capability {
        resource: "question",
        action: "list",
    },
};
