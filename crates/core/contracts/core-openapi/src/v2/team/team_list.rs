use crate::{Auth, Response, Schema, SdkContract};
use core_wire::responses::team::TeamListResponse200;

/// `GET /team` — 获取当前活跃的 Team 列表及成员状态。
pub const TEAM_LIST: SdkContract = SdkContract::v2("team.list")
    .get("/team")
    .internal()
    .auth(Auth::scope("sessions:read"))
    .tags(&["team"])
    .summary("获取当前活跃的 Team 列表及成员状态")
    .returns(Response::json_schema(
        200,
        "TeamListResponse",
        "Team 列表",
        Schema::for_alias::<TeamListResponse200, _>(
            core_wire::responses::team::TeamListResponseSchema,
        ),
    ));
