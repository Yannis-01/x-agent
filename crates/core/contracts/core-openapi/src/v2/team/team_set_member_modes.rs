use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::team::TeamSetMemberModesBody;
use core_wire::requests::team::TeamSetMemberModesPath;
use core_wire::responses::team::TeamSetMemberModesResponse200;

/// `PUT /team/{teamName}/members/modes` — 批量设置 teammate 的权限模式。
pub const TEAM_SET_MEMBER_MODES: Contract = Contract {
    id: "team.set_member_modes",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<TeamSetMemberModesBody>("TeamSetMemberModesBody", true),
    responseType: "TeamSetMemberModeResponse",
    method: "PUT",
    path: "/team/{teamName}/members/modes",
    tags: &["team"],
    summary: "批量设置 teammate 的权限模式",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("team:write"),
    },
    paramsSchema: Some(Schema::derived::<TeamSetMemberModesPath>()),
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "批量设置成功。返回 team_name/updated_count/changes。",
        schema: Some(Schema::derived::<TeamSetMemberModesResponse200>()),
    },
    capability: Capability {
        resource: "team",
        action: "set_member_modes",
    },
};
