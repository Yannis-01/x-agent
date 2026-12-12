use crate::{Auth, Response, SdkContract};
use core_wire::requests::skill::SkillGetPath;
use core_wire::requests::skill::SkillGetQuery;
use core_wire::responses::skill::SkillGetResponse200;

/// `GET /skill/{name}` — 获取 skill 详情。
pub const SKILL_GET: SdkContract = SdkContract::v2("skill.get")
    .get("/skill/{name}")
    .internal()
    .auth(Auth::root())
    .path_params::<SkillGetPath>()
    .query::<SkillGetQuery>()
    .tags(&["skill"])
    .summary("获取 skill 详情")
    .returns(Response::json::<SkillGetResponse200>(
        200,
        "SkillDetailResponse",
        "skill 详情",
    ));
