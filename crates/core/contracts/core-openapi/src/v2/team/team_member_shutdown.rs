use crate::{Auth, Response, SdkContract};
use core_wire::requests::team::TeamMemberShutdownPath;
use core_wire::responses::team::TeamMemberShutdownResponse200;

/// `POST /team/{teamName}/members/{memberName}/shutdown` — 向 teammate 发送优雅关闭请求。
pub const TEAM_MEMBER_SHUTDOWN: SdkContract = SdkContract::v2("team.member.shutdown")
    .post("/team/{teamName}/members/{memberName}/shutdown")
    .internal()
    .auth(Auth::scope("sessions:write"))
    .path_params::<TeamMemberShutdownPath>()
    .tags(&["team"])
    .capability("team", "shutdown")
    .summary("向 teammate 发送优雅关闭请求")
    .returns(Response::json::<TeamMemberShutdownResponse200>(
        200,
        "TeamMemberShutdownResponse",
        "关闭结果",
    ));
