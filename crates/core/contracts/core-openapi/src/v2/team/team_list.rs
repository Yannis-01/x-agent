use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::responses::team::TeamListResponse200;

/// `GET /team` — 获取当前活跃的 Team 列表及成员状态。
pub const TEAM_LIST: Contract = Contract {
    id: "team.list",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "TeamListResponse",
    method: "GET",
    path: "/team",
    tags: &["team"],
    summary: "获取当前活跃的 Team 列表及成员状态",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:read"),
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "Team 列表",
        schema: Some(Schema::for_alias::<TeamListResponse200, _>(
            core_wire::responses::team::TeamListResponseSchema,
        )),
    },
    capability: Capability {
        resource: "team",
        action: "list",
    },
};
