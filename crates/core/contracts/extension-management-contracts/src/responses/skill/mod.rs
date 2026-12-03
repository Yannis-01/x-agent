#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum SkillInfoSource {
    #[serde(rename = "skill")]
    Skill,
    #[serde(rename = "mcp")]
    Mcp,
    #[serde(rename = "command")]
    Command,
    #[serde(rename = "claude")]
    Claude,
    #[serde(rename = "agents")]
    Agents,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum SkillInfoSkillState {
    #[serde(rename = "on")]
    On,
    #[serde(rename = "name-only")]
    NameOnly,
    #[serde(rename = "user-only")]
    UserOnly,
    #[serde(rename = "off")]
    Off,
}

#[doc = "SkillInfoSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct SkillInfo {
    pub name: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub description: Option<String>,
    pub location: String,
    pub content: String,
    #[schemars(required)]
    #[serde(
        rename = "userInvocable",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub user_invocable: Option<bool>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub source: Option<SkillInfoSource>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub scope: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub enabled: Option<bool>,
    #[schemars(required)]
    #[serde(
        rename = "skillState",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub skill_state: Option<SkillInfoSkillState>,
    #[schemars(required)]
    #[serde(
        rename = "pluginName",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub plugin_name: Option<String>,
}

#[doc = "SkillInfoArraySchema"]
pub type SkillInfoArray = Vec<crate::responses::skill::SkillInfo>;

#[doc = "SkillInfoArraySchema"]
#[derive(schemars::JsonSchema)]
#[schemars(rename = "SkillInfoArray", extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
pub struct SkillInfoArraySchema(pub SkillInfoArray);

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct SkillAddResponse {
    pub success: bool,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub message: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub version: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct SkillExistsResponseData {
    #[serde(rename = "isExist")]
    pub is_exist: bool,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct SkillExistsResponse {
    pub success: bool,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub message: Option<String>,
    pub data: SkillExistsResponseData,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct SkillRemoveResponse {
    pub success: bool,
    pub message: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct SkillDisableResponse {
    pub success: bool,
    pub message: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct SkillEnableResponse {
    pub success: bool,
    pub message: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct SkillValidationError {
    #[doc = "出错字段名或位置标识"]
    pub field: String,
    #[doc = "行号，null 表示无法定位"]
    #[schemars(with = "core_wire::openapi_support::Nullable<f64>", transform = core_wire::openapi_support::without_number_format)]
    #[serde(deserialize_with = "core_wire::openapi_support::nullable")]
    pub line: Option<f64>,
    #[doc = "错误原因"]
    pub message: String,
    #[doc = "修复建议"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub suggestion: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct SkillValidateResponse {
    #[doc = "校验是否通过"]
    pub valid: bool,
    #[doc = "错误列表"]
    pub errors: Vec<crate::responses::skill::SkillValidationError>,
}

#[doc = "GET /skill (`skill.list`). 200 application/json. Skills 列表"]
pub type SkillListResponse200 = crate::responses::skill::SkillInfoArray;

#[doc = "DELETE /skill (`skill.remove`). 200 application/json. 移除 skill 的结果"]
pub type SkillRemoveResponse200 = crate::responses::skill::SkillRemoveResponse;

#[doc = "POST /skill/add (`skill.add`). 200 application/json. 添加 skill 的结果"]
pub type SkillAddResponse200 = crate::responses::skill::SkillAddResponse;

#[doc = "GET /skill/exists (`skill.exists`). 200 application/json. skill 是否存在"]
pub type SkillExistsResponse200 = crate::responses::skill::SkillExistsResponse;

#[doc = "POST /skill/disable (`skill.disable`). 200 application/json. 禁用 skill 的结果"]
pub type SkillDisableResponse200 = crate::responses::skill::SkillDisableResponse;

#[doc = "POST /skill/enable (`skill.enable`). 200 application/json. 启用 skill 的结果"]
pub type SkillEnableResponse200 = crate::responses::skill::SkillEnableResponse;

#[doc = "POST /skill/validate (`skill.validate`). 200 application/json. 校验结果"]
pub type SkillValidateResponse200 = crate::responses::skill::SkillValidateResponse;
