use crate::{Auth, Response, SdkContract};
use core_wire::requests::session::SessionSuggestionPath;
use core_wire::responses::session::SessionSuggestionResponse200;

/// `POST /session/{sessionID}/suggestion` — 基于会话上下文生成下一条输入建议。
pub const SESSION_SUGGESTION: SdkContract = SdkContract::v2("session.suggestion")
    .post("/session/{sessionID}/suggestion")
    .internal()
    .auth(Auth::scope("sessions:read"))
    .path_params::<SessionSuggestionPath>()
    .tags(&["session"])
    .summary("基于会话上下文生成下一条输入建议")
    .returns(Response::json::<SessionSuggestionResponse200>(
        200,
        "SuggestionResponse",
        "建议生成结果",
    ));
