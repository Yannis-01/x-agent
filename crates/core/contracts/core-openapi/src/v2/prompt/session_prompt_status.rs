use crate::{Auth, Response, SdkContract};
use core_wire::requests::prompt::SessionPromptStatusPath;
use core_wire::requests::prompt::SessionPromptStatusQuery;
use core_wire::responses::prompt::SessionPromptStatusResponse200;

pub const SESSION_PROMPT_STATUS: SdkContract = SdkContract::v2("session.prompt_status")
    .get("/session/{sessionID}/prompt/{promptID}/status")
    .public()
    .auth(Auth::scope("sessions:read"))
    .path_params::<SessionPromptStatusPath>()
    .query::<SessionPromptStatusQuery>()
    .tags(&["prompt"])
    .client_method("getPromptStatus")
    .summary("查询单次 prompt 状态")
    .returns(Response::json::<SessionPromptStatusResponse200>(
        200,
        "PromptStatusResponse",
        "prompt 运行状态",
    ));
