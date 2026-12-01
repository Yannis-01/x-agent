use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::skill::SkillExistsQuery;
use core_wire::responses::skill::SkillExistsResponse200;

pub const SKILL_EXISTS: Contract = Contract {
    id: "skill.exists",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "SkillExistsResponse",
    method: "GET",
    path: "/skill/exists",
    tags: &["skill"],
    summary: "检查 skill 是否存在",
    description: None,
    auth: Auth {
        kind: "root",
        scope: None,
    },
    paramsSchema: None,
    querySchema: Some(Schema::of::<SkillExistsQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "skill 是否存在",
        schema: Some(Schema::of::<SkillExistsResponse200>()),
    },
    capability: Capability {
        resource: "skill",
        action: "exists",
    },
};
