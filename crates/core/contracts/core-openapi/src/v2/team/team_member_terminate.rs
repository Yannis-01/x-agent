use crate::{Auth, Response, SdkContract};
use core_wire::requests::team::TeamMemberTerminatePath;
use core_wire::responses::team::TeamMemberTerminateResponse200;

/// `DELETE /team/{teamName}/members/{memberName}` — 强制终止 teammate。
pub const TEAM_MEMBER_TERMINATE: SdkContract = SdkContract::v2("team.member.terminate")
    .delete("/team/{teamName}/members/{memberName}")
    .internal()
    .auth(Auth::scope("sessions:write"))
    .path_params::<TeamMemberTerminatePath>()
    .tags(&["team"])
    .capability("team", "terminate")
    .summary("强制终止 teammate")
    .returns(Response::json::<TeamMemberTerminateResponse200>(
        200,
        "TeamMemberTerminateResponse",
        "终止结果",
    ));
