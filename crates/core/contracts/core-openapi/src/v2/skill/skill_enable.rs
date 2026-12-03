use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use extension_management_contracts::requests::skill::SkillEnableBody;
use extension_management_contracts::responses::skill::SkillEnableResponse200;

pub const SKILL_ENABLE: Contract = Contract {
    id: "skill.enable",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<SkillEnableBody>("SkillEnableRequest", true),
    responseType: "SkillEnableResponse",
    method: "POST",
    path: "/skill/enable",
    tags: &["skill"],
    summary: "启用 skill",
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
        description: "启用 skill 的结果",
        schema: Some(Schema::of::<SkillEnableResponse200>()),
    },
    capability: Capability {
        resource: "skill",
        action: "enable",
    },
};
