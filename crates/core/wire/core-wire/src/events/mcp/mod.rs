#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventMcpToolsChangedType {
    #[serde(rename = "mcp.tools.changed")]
    McpToolsChanged,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventMcpToolsChangedProperties {
    pub server: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventMcpToolsChanged {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventMcpToolsChangedType,
    pub properties: EventMcpToolsChangedProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventMcpConfigChangedType {
    #[serde(rename = "mcp.config_changed")]
    McpConfigChanged,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::implicit_type)]
pub enum EventMcpConfigChangedPropertiesAction {
    #[serde(rename = "added")]
    Added,
    #[serde(rename = "removed")]
    Removed,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventMcpConfigChangedProperties {
    pub action: EventMcpConfigChangedPropertiesAction,
    pub name: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub scope: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventMcpConfigChanged {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventMcpConfigChangedType,
    pub properties: EventMcpConfigChangedProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventMcpStatusType {
    #[serde(rename = "mcp.status")]
    McpStatus,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::implicit_type)]
pub enum EventMcpStatusPropertiesStatus {
    #[serde(rename = "connected")]
    Connected,
    #[serde(rename = "failed")]
    Failed,
    #[serde(rename = "disabled")]
    Disabled,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventMcpStatusProperties {
    #[serde(rename = "serverName")]
    pub server_name: String,
    pub status: EventMcpStatusPropertiesStatus,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    pub tool_count: f64,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub error: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventMcpStatus {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventMcpStatusType,
    pub properties: EventMcpStatusProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventMcpSessionUpdateType {
    #[serde(rename = "mcp.session_update")]
    McpSessionUpdate,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::implicit_type)]
pub enum EventMcpSessionUpdatePropertiesAction {
    #[serde(rename = "connected")]
    Connected,
    #[serde(rename = "removed")]
    Removed,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventMcpSessionUpdateProperties {
    pub action: EventMcpSessionUpdatePropertiesAction,
    #[serde(rename = "serverName")]
    pub server_name: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub connection: Option<::std::collections::BTreeMap<String, ::serde_json::Value>>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub tools: Option<Vec<String>>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventMcpSessionUpdate {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventMcpSessionUpdateType,
    pub properties: EventMcpSessionUpdateProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventMcpSessionReloadType {
    #[serde(rename = "mcp.session_reload")]
    McpSessionReload,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventMcpSessionReloadProperties {
    pub directory: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventMcpSessionReload {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventMcpSessionReloadType,
    pub properties: EventMcpSessionReloadProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventMcpElicitationRequestType {
    #[serde(rename = "mcp.elicitation_request")]
    McpElicitationRequest,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::implicit_type)]
pub enum EventMcpElicitationRequestPropertiesMode {
    #[serde(rename = "form")]
    Form,
    #[serde(rename = "url")]
    Url,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventMcpElicitationRequestProperties {
    #[serde(rename = "serverName")]
    pub server_name: String,
    pub mode: EventMcpElicitationRequestPropertiesMode,
    pub message: String,
    #[schemars(required)]
    #[serde(
        rename = "elicitationId",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub elicitation_id: Option<String>,
    #[schemars(required)]
    #[serde(
        rename = "requestId",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub request_id: Option<String>,
    #[schemars(required)]
    #[serde(
        rename = "requestedSchema",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub requested_schema: Option<::std::collections::BTreeMap<String, ::serde_json::Value>>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub url: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventMcpElicitationRequest {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventMcpElicitationRequestType,
    pub properties: EventMcpElicitationRequestProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventMcpElicitationCompleteType {
    #[serde(rename = "mcp.elicitation_complete")]
    McpElicitationComplete,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventMcpElicitationCompleteProperties {
    #[serde(rename = "serverName")]
    pub server_name: String,
    #[serde(rename = "elicitationId")]
    pub elicitation_id: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventMcpElicitationComplete {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventMcpElicitationCompleteType,
    pub properties: EventMcpElicitationCompleteProperties,
}
