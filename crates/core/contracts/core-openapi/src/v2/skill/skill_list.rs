use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use extension_management_contracts::requests::skill::SkillListQuery;
use extension_management_contracts::responses::skill::SkillListResponse200;

pub const SKILL_LIST: Contract = Contract {
    id: "skill.list",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "SkillInfoArray",
    method: "GET",
    path: "/skill",
    tags: &["skill"],
    summary: "列出 skills",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("discovery:read"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::of::<SkillListQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "Skills 列表",
        schema: Some(Schema::for_alias::<SkillListResponse200, _>(
            extension_management_contracts::responses::skill::SkillInfoArraySchema,
        )),
    },
    capability: Capability {
        resource: "skill",
        action: "list",
    },
};
