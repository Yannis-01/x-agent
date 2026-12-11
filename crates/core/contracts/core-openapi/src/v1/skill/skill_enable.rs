use crate::{Auth, Body, Response, SdkContract};
use extension_management_contracts::requests::skill::SkillEnableBody;
use extension_management_contracts::responses::skill::SkillEnableResponse200;

pub const SKILL_ENABLE: SdkContract = SdkContract::v1("skill.enable")
    .post("/skill/enable")
    .public()
    .auth(Auth::root())
    .body(Body::required_json::<SkillEnableBody>("SkillEnableRequest"))
    .tags(&["skill"])
    .summary("启用 skill")
    .returns(Response::json::<SkillEnableResponse200>(
        200,
        "SkillEnableResponse",
        "启用 skill 的结果",
    ));
