#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum AgentInfoMode {
    #[serde(rename = "subagent")]
    Subagent,
    #[serde(rename = "primary")]
    Primary,
    #[serde(rename = "all")]
    All,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct AgentInfoModel {
    #[serde(rename = "modelID")]
    pub model_id: String,
    #[serde(rename = "providerID")]
    pub provider_id: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum AgentInfoSource {
    #[serde(rename = "built-in")]
    BuiltIn,
    #[serde(rename = "plugin")]
    Plugin,
    #[serde(rename = "userSettings")]
    UserSettings,
    #[serde(rename = "additionalSettings")]
    AdditionalSettings,
    #[serde(rename = "projectSettings")]
    ProjectSettings,
    #[serde(rename = "localSettings")]
    LocalSettings,
    #[serde(rename = "flagSettings")]
    FlagSettings,
    #[serde(rename = "claude")]
    Claude,
    #[serde(rename = "agents")]
    Agents,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum AgentInfoMemory {
    #[serde(rename = "user")]
    User,
    #[serde(rename = "project")]
    Project,
    #[serde(rename = "local")]
    Local,
}

#[doc = "AgentInfoSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct AgentInfo {
    pub name: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub description: Option<String>,
    pub mode: AgentInfoMode,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub native: Option<bool>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub hidden: Option<bool>,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        rename = "topP",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub top_p: Option<f64>,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub temperature: Option<f64>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub color: Option<String>,
    #[schemars(with = "crate::responses::session::PermissionRulesetSchema")]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub permission: Option<crate::responses::session::PermissionRuleset>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub model: Option<AgentInfoModel>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub variant: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub prompt: Option<String>,
    #[schemars(extend("propertyNames" = {"type":"string"}), transform = crate::openapi_support::open_properties)]
    pub options: ::std::collections::BTreeMap<String, ::serde_json::Value>,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub steps: Option<f64>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub source: Option<AgentInfoSource>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub tools: Option<Vec<String>>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub skills: Option<Vec<String>>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub filename: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub version: Option<String>,
    #[schemars(required)]
    #[serde(
        rename = "permissionMode",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub permission_mode: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub memory: Option<AgentInfoMemory>,
}

#[doc = "AgentInfoArraySchema"]
pub type AgentInfoArray = Vec<crate::responses::app::AgentInfo>;

#[doc = "AgentInfoArraySchema"]
#[derive(schemars::JsonSchema)]
#[schemars(rename = "AgentInfoArray", extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
pub struct AgentInfoArraySchema(pub AgentInfoArray);

#[doc = "GET /agent (`app.agents`). 200 application/json. Agents"]
pub type AppAgentsResponse200 = crate::responses::app::AgentInfoArray;
