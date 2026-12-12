use crate::{Auth, Response, Schema, SdkContract};
use core_wire::requests::question::QuestionListQuery;
use core_wire::responses::question::QuestionListResponse200;

pub const QUESTION_LIST: SdkContract = SdkContract::v1("question.list")
    .get("/question")
    .public()
    .auth(Auth::scope("questions:read"))
    .query::<QuestionListQuery>()
    .tags(&["question"])
    .summary("List pending questions")
    .returns(Response::json_schema(
        200,
        "QuestionRequestArray",
        "Pending question requests",
        Schema::for_alias::<QuestionListResponse200, _>(
            core_wire::responses::question::QuestionRequestArraySchema,
        ),
    ));
