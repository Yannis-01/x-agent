use crate::{Auth, Response, Schema, SdkContract};
use extension_management_contracts::requests::skill::SkillListQuery;
use extension_management_contracts::responses::skill::SkillListResponse200;

pub const SKILL_LIST: SdkContract = SdkContract::v1("skill.list")
    .get("/skill")
    .public()
    .auth(Auth::scope("discovery:read"))
    .query::<SkillListQuery>()
    .tags(&["skill"])
    .summary("列出 skills")
    .returns(Response::json_schema(
        200,
        "SkillInfoArray",
        "Skills 列表",
        Schema::for_alias::<SkillListResponse200, _>(
            extension_management_contracts::responses::skill::SkillInfoArraySchema,
        ),
    ));
