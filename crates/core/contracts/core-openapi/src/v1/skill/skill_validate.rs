use crate::{Auth, Body, Response, SdkContract};
use extension_management_contracts::requests::skill::SkillValidateBody;
use extension_management_contracts::responses::skill::SkillValidateResponse200;

pub const SKILL_VALIDATE: SdkContract = SdkContract::v1("skill.validate")
    .post("/skill/validate")
    .public()
    .auth(Auth::root())
    .body(Body::required_json::<SkillValidateBody>(
        "SkillValidateRequest",
    ))
    .tags(&["skill"])
    .summary("校验 skill 文件格式")
    .returns(Response::json::<SkillValidateResponse200>(
        200,
        "SkillValidateResponse",
        "校验结果",
    ));
