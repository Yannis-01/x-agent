use crate::{Auth, Body, Response, SdkContract};
use extension_management_contracts::requests::skill::SkillRemoveBody;
use extension_management_contracts::responses::skill::SkillRemoveResponse200;

pub const SKILL_REMOVE: SdkContract = SdkContract::v2("skill.remove")
    .delete("/skill")
    .public()
    .auth(Auth::root())
    .body(Body::required_json::<SkillRemoveBody>("SkillRemoveRequest"))
    .tags(&["skill"])
    .summary("移除/卸载 skill")
    .returns(Response::json::<SkillRemoveResponse200>(
        200,
        "SkillRemoveResponse",
        "移除 skill 的结果",
    ));
