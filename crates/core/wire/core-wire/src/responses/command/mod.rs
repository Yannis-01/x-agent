#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, extend("default" = "command"))]
pub enum CommandInfoSource {
    #[serde(rename = "command")]
    Command,
    #[serde(rename = "mcp")]
    Mcp,
    #[serde(rename = "skill")]
    Skill,
    #[serde(rename = "builtin")]
    Builtin,
    #[serde(rename = "bundled")]
    Bundled,
    #[serde(rename = "plugin")]
    Plugin,
    #[serde(rename = "extension")]
    Extension,
    #[serde(rename = "claude")]
    Claude,
    #[serde(rename = "agents")]
    Agents,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum CommandInfoType {
    #[serde(rename = "prompt")]
    Prompt,
    #[serde(rename = "local")]
    Local,
    #[serde(rename = "local-jsx")]
    LocalJsx,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum CommandInfoScope {
    #[serde(rename = "project")]
    Project,
    #[serde(rename = "global")]
    Global,
    #[serde(rename = "userPlugin")]
    UserPlugin,
    #[serde(rename = "projectPlugin")]
    ProjectPlugin,
    #[serde(rename = "localPlugin")]
    LocalPlugin,
}

#[doc = "CommandInfoSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct CommandInfo {
    pub name: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub id: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub description: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub agent: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub model: Option<String>,
    #[schemars(required, extend("default" = "command"))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub source: Option<CommandInfoSource>,
    #[schemars(required)]
    #[serde(
        rename = "type",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub field_type: Option<CommandInfoType>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub template: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub scope: Option<CommandInfoScope>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub subtask: Option<bool>,
    pub hints: Vec<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub location: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub version: Option<String>,
}

#[doc = "CommandInfoArraySchema"]
pub type CommandInfoArray = Vec<crate::responses::command::CommandInfo>;

#[doc = "CommandInfoArraySchema"]
#[derive(schemars::JsonSchema)]
#[schemars(rename = "CommandInfoArray", extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
pub struct CommandInfoArraySchema(pub CommandInfoArray);

#[doc = "GET /command (`command.list`). 200 application/json. Commands"]
pub type CommandListResponse200 = crate::responses::command::CommandInfoArray;
