use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::team::TeamMemberTerminatePath;
use core_wire::responses::team::TeamMemberTerminateResponse200;

/// `DELETE /team/{teamName}/members/{memberName}` — 强制终止 teammate。
pub const TEAM_MEMBER_TERMINATE: Contract = Contract {
    id: "team.member.terminate",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "TeamMemberTerminateResponse",
    method: "DELETE",
    path: "/team/{teamName}/members/{memberName}",
    tags: &["team"],
    summary: "强制终止 teammate",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:write"),
    },
    paramsSchema: Some(Schema::derived::<TeamMemberTerminatePath>()),
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "终止结果",
        schema: Some(Schema::derived::<TeamMemberTerminateResponse200>()),
    },
    capability: Capability {
        resource: "team",
        action: "terminate",
    },
};
