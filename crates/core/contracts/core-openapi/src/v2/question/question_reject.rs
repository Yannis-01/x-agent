use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::question::QuestionRejectPath;
use core_wire::requests::question::QuestionRejectQuery;
use core_wire::responses::question::QuestionRejectResponse200;

pub const QUESTION_REJECT: Contract = Contract {
    id: "question.reject",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "BooleanResponse",
    method: "POST",
    path: "/question/{requestID}/reject",
    tags: &["question"],
    summary: "Reject a question",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("questions:reply"),
    },
    paramsSchema: Some(Schema::of::<QuestionRejectPath>()),
    querySchema: Some(Schema::of::<QuestionRejectQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "Question reject result",
        schema: Some(Schema::for_alias::<QuestionRejectResponse200, _>(
            core_wire::responses::instance::BooleanResponseSchema,
        )),
    },
    capability: Capability {
        resource: "question",
        action: "reject",
    },
};
