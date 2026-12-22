use crate::{Auth, Response, Schema, SdkContract};
use core_wire::requests::prompt::SessionAbortPath;
use core_wire::requests::prompt::SessionAbortQuery;
use core_wire::responses::prompt::SessionAbortResponse200;

pub const SESSION_ABORT: SdkContract = SdkContract::v2("session.abort")
    .post("/session/{sessionID}/abort")
    .public()
    .auth(Auth::scope("prompt:write"))
    .path_params::<SessionAbortPath>()
    .query::<SessionAbortQuery>()
    .tags(&["prompt"])
    .summary("中止 prompt")
    .returns(Response::json_schema(
        200,
        "SessionAbortResponse",
        "中止结果",
        Schema::for_alias::<SessionAbortResponse200, _>(
            core_wire::responses::prompt::SessionAbortResponseSchema,
        ),
    ));
