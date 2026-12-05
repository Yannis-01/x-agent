use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::team::TeamMemberShutdownPath;
use core_wire::responses::team::TeamMemberShutdownResponse200;

/// `POST /team/{teamName}/members/{memberName}/shutdown` — 向 teammate 发送优雅关闭请求。
pub const TEAM_MEMBER_SHUTDOWN: Contract = Contract {
    id: "team.member.shutdown",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "TeamMemberShutdownResponse",
    method: "POST",
    path: "/team/{teamName}/members/{memberName}/shutdown",
    tags: &["team"],
    summary: "向 teammate 发送优雅关闭请求",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("sessions:write"),
    },
    paramsSchema: Some(Schema::derived::<TeamMemberShutdownPath>()),
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "关闭结果",
        schema: Some(Schema::derived::<TeamMemberShutdownResponse200>()),
    },
    capability: Capability {
        resource: "team",
        action: "shutdown",
    },
};
