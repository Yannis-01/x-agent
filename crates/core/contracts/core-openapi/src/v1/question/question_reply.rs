use crate::{Auth, Body, Response, Schema, SdkContract};
use core_wire::requests::question::QuestionReplyBody;
use core_wire::requests::question::QuestionReplyPath;
use core_wire::requests::question::QuestionReplyQuery;
use core_wire::responses::question::QuestionReplyResponse200;

pub const QUESTION_REPLY: SdkContract = SdkContract::v1("question.reply")
    .post("/question/{requestID}/reply")
    .public()
    .auth(Auth::scope("questions:reply"))
    .path_params::<QuestionReplyPath>()
    .query::<QuestionReplyQuery>()
    .body(Body::required_json::<QuestionReplyBody>(
        "QuestionReplyRequest",
    ))
    .tags(&["question"])
    .summary("Reply to a question")
    .returns(Response::json_schema(
        200,
        "BooleanResponse",
        "Question reply result",
        Schema::for_alias::<QuestionReplyResponse200, _>(
            core_wire::responses::instance::BooleanResponseSchema,
        ),
    ));
