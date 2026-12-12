use crate::{Auth, Body, Response, SdkContract};
use extension_management_contracts::requests::skill::SkillAddBody;
use extension_management_contracts::responses::skill::SkillAddResponse200;

pub const SKILL_ADD: SdkContract = SdkContract::v2("skill.add")
    .post("/skill/add")
    .public()
    .auth(Auth::root())
    .body(Body::required_json::<SkillAddBody>("SkillAddRequest"))
    .tags(&["skill"])
    .summary("添加/安装 skill")
    .returns(Response::json::<SkillAddResponse200>(
        200,
        "SkillAddResponse",
        "添加 skill 的结果",
    ));
