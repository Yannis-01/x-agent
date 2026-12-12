use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::prompt::SessionPromptAsyncBody;
use core_wire::requests::prompt::SessionPromptAsyncPath;
use core_wire::requests::prompt::SessionPromptAsyncQuery;
use core_wire::responses::prompt::SessionPromptAsyncResponse202;

pub const SESSION_PROMPT_ASYNC: SdkContract = SdkContract::v2("session.prompt_async")
    .post("/session/{sessionID}/prompt_async")
    .public()
    .auth(Auth::scope("prompt:write"))
    .path_params::<SessionPromptAsyncPath>()
    .query::<SessionPromptAsyncQuery>()
    .body(Body::required_json::<SessionPromptAsyncBody>(
        "PromptAsyncRequest",
    ))
    .tags(&["prompt"])
    .client_method("promptAsync")
    .summary("启动 prompt")
    .returns(Response::json::<SessionPromptAsyncResponse202>(
        202,
        "AcceptedPromptResponse",
        "已接受的 prompt，返回 promptId 供客户端追踪",
    ));
