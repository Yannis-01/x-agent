use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::skill::SkillGetPath;
use core_wire::requests::skill::SkillGetQuery;
use core_wire::responses::skill::SkillGetResponse200;

/// `GET /skill/{name}` — 获取 skill 详情。
pub const SKILL_GET: Contract = Contract {
    id: "skill.get",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "SkillDetailResponse",
    method: "GET",
    path: "/skill/{name}",
    tags: &["skill"],
    summary: "获取 skill 详情",
    description: None,
    auth: Auth {
        kind: "root",
        scope: None,
    },
    paramsSchema: Some(Schema::derived::<SkillGetPath>()),
    querySchema: Some(Schema::derived::<SkillGetQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "skill 详情",
        schema: Some(Schema::derived::<SkillGetResponse200>()),
    },
    capability: Capability {
        resource: "skill",
        action: "get",
    },
};
