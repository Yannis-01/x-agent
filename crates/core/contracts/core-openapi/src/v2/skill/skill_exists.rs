use crate::{Auth, Response, SdkContract};
use extension_management_contracts::requests::skill::SkillExistsQuery;
use extension_management_contracts::responses::skill::SkillExistsResponse200;

pub const SKILL_EXISTS: SdkContract = SdkContract::v2("skill.exists")
    .get("/skill/exists")
    .public()
    .auth(Auth::root())
    .query::<SkillExistsQuery>()
    .tags(&["skill"])
    .summary("检查 skill 是否存在")
    .returns(Response::json::<SkillExistsResponse200>(
        200,
        "SkillExistsResponse",
        "skill 是否存在",
    ));
