use crate::{Auth, Body, Response, Schema, SdkContract};
use core_wire::requests::session::SessionSummarizeBody;
use core_wire::requests::session::SessionSummarizePath;
use core_wire::requests::session::SessionSummarizeQuery;
use core_wire::responses::session::SessionSummarizeResponse200V1;

pub const SESSION_SUMMARIZE: SdkContract = SdkContract::v1("session.summarize")
    .post("/session/{sessionID}/summarize")
    .public()
    .auth(Auth::scope("sessions:write"))
    .path_params::<SessionSummarizePath>()
    .query::<SessionSummarizeQuery>()
    .body(Body::required_json::<SessionSummarizeBody>(
        "SessionSummarizeRequest",
    ))
    .tags(&["session"])
    .summary("总结会话")
    .returns(Response::json_schema(
        200,
        "BooleanResponse",
        "Summarized",
        Schema::for_alias::<SessionSummarizeResponse200V1, _>(
            core_wire::responses::instance::BooleanResponseSchema,
        ),
    ));
