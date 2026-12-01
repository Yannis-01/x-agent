use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::question::QuestionReplyBody;
use core_wire::requests::question::QuestionReplyPath;
use core_wire::requests::question::QuestionReplyQuery;
use core_wire::responses::question::QuestionReplyResponse200;

pub const QUESTION_REPLY: Contract = Contract {
    id: "question.reply",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<QuestionReplyBody>("QuestionReplyRequest", true),
    responseType: "BooleanResponse",
    method: "POST",
    path: "/question/{requestID}/reply",
    tags: &["question"],
    summary: "Reply to a question",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("questions:reply"),
    },
    paramsSchema: Some(Schema::of::<QuestionReplyPath>()),
    querySchema: Some(Schema::of::<QuestionReplyQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "Question reply result",
        schema: Some(Schema::for_alias::<QuestionReplyResponse200, _>(
            core_wire::responses::instance::BooleanResponseSchema,
        )),
    },
    capability: Capability {
        resource: "question",
        action: "reply",
    },
};
