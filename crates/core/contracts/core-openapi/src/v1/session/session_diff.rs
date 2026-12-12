use crate::{Auth, Response, Schema, SdkContract};
use core_wire::requests::session::SessionDiffPath;
use core_wire::requests::session::SessionDiffQuery;
use core_wire::responses::session::SessionDiffResponse200;

pub const SESSION_DIFF: SdkContract = SdkContract::v1("session.diff")
    .get("/session/{sessionID}/diff")
    .public()
    .auth(Auth::scope("sessions:read"))
    .path_params::<SessionDiffPath>()
    .query::<SessionDiffQuery>()
    .tags(&["session"])
    .summary("获取会话 diff")
    .returns(Response::json_schema(
        200,
        "SnapshotFileDiffArray",
        "会话 diff",
        Schema::for_alias::<SessionDiffResponse200, _>(
            core_wire::responses::session::SnapshotFileDiffArraySchema,
        ),
    ));
