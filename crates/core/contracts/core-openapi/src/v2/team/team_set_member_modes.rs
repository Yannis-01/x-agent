use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::team::TeamSetMemberModesBody;
use core_wire::requests::team::TeamSetMemberModesPath;
use core_wire::responses::team::TeamSetMemberModesResponse200;

/// `PUT /team/{teamName}/members/modes` — 批量设置 teammate 的权限模式。
pub const TEAM_SET_MEMBER_MODES: SdkContract = SdkContract::v2("team.set_member_modes")
    .put("/team/{teamName}/members/modes")
    .internal()
    .auth(Auth::scope("team:write"))
    .path_params::<TeamSetMemberModesPath>()
    .body(Body::required_json::<TeamSetMemberModesBody>(
        "TeamSetMemberModesBody",
    ))
    .tags(&["team"])
    .summary("批量设置 teammate 的权限模式")
    .returns(Response::json::<TeamSetMemberModesResponse200>(
        200,
        "TeamSetMemberModeResponse",
        "批量设置成功。返回 team_name/updated_count/changes。",
    ));
