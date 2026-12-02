use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::skill::SkillAddBody;
use core_wire::responses::skill::SkillAddResponse200;

pub const SKILL_ADD: Contract = Contract {
    id: "skill.add",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::json::<SkillAddBody>("SkillAddRequest", true),
    responseType: "SkillAddResponse",
    method: "POST",
    path: "/skill/add",
    tags: &["skill"],
    summary: "添加/安装 skill",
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
        description: "添加 skill 的结果",
        schema: Some(Schema::of::<SkillAddResponse200>()),
    },
    capability: Capability {
        resource: "skill",
        action: "add",
    },
};
