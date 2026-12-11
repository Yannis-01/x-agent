use crate::{Auth, Response, Schema, SdkContract};
use core_wire::requests::question::QuestionRejectPath;
use core_wire::requests::question::QuestionRejectQuery;
use core_wire::responses::question::QuestionRejectResponse200;

pub const QUESTION_REJECT: SdkContract = SdkContract::v2("question.reject")
    .post("/question/{requestID}/reject")
    .public()
    .auth(Auth::scope("questions:reply"))
    .path_params::<QuestionRejectPath>()
    .query::<QuestionRejectQuery>()
    .tags(&["question"])
    .summary("Reject a question")
    .returns(Response::json_schema(
        200,
        "BooleanResponse",
        "Question reject result",
        Schema::for_alias::<QuestionRejectResponse200, _>(
            core_wire::responses::instance::BooleanResponseSchema,
        ),
    ));
