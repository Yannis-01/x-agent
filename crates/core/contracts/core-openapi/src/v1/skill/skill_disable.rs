use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::skill::SkillDisableBody;
use core_wire::responses::skill::SkillDisableResponse200;

pub const SKILL_DISABLE: Contract = Contract {
    id: "skill.disable",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<SkillDisableBody>("SkillDisableRequest", true),
    responseType: "SkillDisableResponse",
    method: "POST",
    path: "/skill/disable",
    tags: &["skill"],
    summary: "禁用 skill",
    description: None,
    auth: Auth {
        kind: "root",
        scope: None,
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "禁用 skill 的结果",
        schema: Some(Schema::of::<SkillDisableResponse200>()),
    },
    capability: Capability {
        resource: "skill",
        action: "disable",
    },
};
