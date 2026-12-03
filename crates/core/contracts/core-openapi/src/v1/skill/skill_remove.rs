use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use extension_management_contracts::requests::skill::SkillRemoveBody;
use extension_management_contracts::responses::skill::SkillRemoveResponse200;

pub const SKILL_REMOVE: Contract = Contract {
    id: "skill.remove",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<SkillRemoveBody>("SkillRemoveRequest", true),
    responseType: "SkillRemoveResponse",
    method: "DELETE",
    path: "/skill",
    tags: &["skill"],
    summary: "移除/卸载 skill",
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
        description: "移除 skill 的结果",
        schema: Some(Schema::of::<SkillRemoveResponse200>()),
    },
    capability: Capability {
        resource: "skill",
        action: "remove",
    },
};
