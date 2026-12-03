use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use extension_management_contracts::requests::skill::SkillValidateBody;
use extension_management_contracts::responses::skill::SkillValidateResponse200;

pub const SKILL_VALIDATE: Contract = Contract {
    id: "skill.validate",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<SkillValidateBody>("SkillValidateRequest", true),
    responseType: "SkillValidateResponse",
    method: "POST",
    path: "/skill/validate",
    tags: &["skill"],
    summary: "校验 skill 文件格式",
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
        description: "校验结果",
        schema: Some(Schema::of::<SkillValidateResponse200>()),
    },
    capability: Capability {
        resource: "skill",
        action: "validate",
    },
};
