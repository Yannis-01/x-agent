use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::session::SessionSummarizeBody;
use core_wire::requests::session::SessionSummarizePath;
use core_wire::requests::session::SessionSummarizeQuery;
use core_wire::responses::session::SessionSummarizeResponse200V2;

pub const SESSION_SUMMARIZE: SdkContract = SdkContract::v2("session.summarize")
    .post("/session/{sessionID}/summarize")
    .public()
    .auth(Auth::scope("sessions:write"))
    .path_params::<SessionSummarizePath>()
    .query::<SessionSummarizeQuery>()
    .body(Body::required_json::<SessionSummarizeBody>(
        "SessionSummarizeRequest",
    ))
    .tags(&["session"])
    .summary("总结会话（V2 返回摘要文本和 token 数据）")
    .returns(Response::json::<SessionSummarizeResponse200V2>(
        200,
        "SessionSummarizeResponse",
        "Summarized",
    ));
