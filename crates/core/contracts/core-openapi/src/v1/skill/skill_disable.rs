use crate::{Auth, Body, Response, SdkContract};
use extension_management_contracts::requests::skill::SkillDisableBody;
use extension_management_contracts::responses::skill::SkillDisableResponse200;

pub const SKILL_DISABLE: SdkContract = SdkContract::v1("skill.disable")
    .post("/skill/disable")
    .public()
    .auth(Auth::root())
    .body(Body::required_json::<SkillDisableBody>(
        "SkillDisableRequest",
    ))
    .tags(&["skill"])
    .summary("禁用 skill")
    .returns(Response::json::<SkillDisableResponse200>(
        200,
        "SkillDisableResponse",
        "禁用 skill 的结果",
    ));
