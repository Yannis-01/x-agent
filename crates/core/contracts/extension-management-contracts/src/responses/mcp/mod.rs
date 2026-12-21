#[doc = "DeleteResponseSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct DeleteResponse {
    pub deleted: core_wire::LiteralBool<true>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = core_wire::openapi_support::singleton_const)]
pub enum McpConnectedStatusStatus {
    #[serde(rename = "connected")]
    Connected,
}

#[doc = "当前生效的配置来源 scope"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum McpConnectedStatusScope {
    #[serde(rename = "local")]
    Local,
    #[serde(rename = "project")]
    Project,
    #[serde(rename = "additional")]
    Additional,
    #[serde(rename = "user")]
    User,
    #[serde(rename = "dynamic")]
    Dynamic,
    #[serde(rename = "enterprise")]
    Enterprise,
    #[serde(rename = "managed")]
    Managed,
}

#[doc = "McpConnectedStatusSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct McpConnectedStatus {
    pub status: McpConnectedStatusStatus,
    #[doc = "当前生效的配置来源 scope"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub scope: Option<McpConnectedStatusScope>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = core_wire::openapi_support::singleton_const)]
pub enum McpDisabledStatusStatus {
    #[serde(rename = "disabled")]
    Disabled,
}

#[doc = "当前生效的配置来源 scope"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum McpDisabledStatusScope {
    #[serde(rename = "local")]
    Local,
    #[serde(rename = "project")]
    Project,
    #[serde(rename = "additional")]
    Additional,
    #[serde(rename = "user")]
    User,
    #[serde(rename = "dynamic")]
    Dynamic,
    #[serde(rename = "enterprise")]
    Enterprise,
    #[serde(rename = "managed")]
    Managed,
}

#[doc = "McpDisabledStatusSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct McpDisabledStatus {
    pub status: McpDisabledStatusStatus,
    #[doc = "当前生效的配置来源 scope"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub scope: Option<McpDisabledStatusScope>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = core_wire::openapi_support::singleton_const)]
pub enum McpFailedStatusStatus {
    #[serde(rename = "failed")]
    Failed,
}

#[doc = "当前生效的配置来源 scope"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum McpFailedStatusScope {
    #[serde(rename = "local")]
    Local,
    #[serde(rename = "project")]
    Project,
    #[serde(rename = "additional")]
    Additional,
    #[serde(rename = "user")]
    User,
    #[serde(rename = "dynamic")]
    Dynamic,
    #[serde(rename = "enterprise")]
    Enterprise,
    #[serde(rename = "managed")]
    Managed,
}

#[doc = "McpFailedStatusSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct McpFailedStatus {
    pub status: McpFailedStatusStatus,
    pub error: String,
    #[doc = "当前生效的配置来源 scope"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub scope: Option<McpFailedStatusScope>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = core_wire::openapi_support::singleton_const)]
pub enum McpNeedsAuthStatusStatus {
    #[serde(rename = "needs_auth")]
    NeedsAuth,
}

#[doc = "当前生效的配置来源 scope"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum McpNeedsAuthStatusScope {
    #[serde(rename = "local")]
    Local,
    #[serde(rename = "project")]
    Project,
    #[serde(rename = "additional")]
    Additional,
    #[serde(rename = "user")]
    User,
    #[serde(rename = "dynamic")]
    Dynamic,
    #[serde(rename = "enterprise")]
    Enterprise,
    #[serde(rename = "managed")]
    Managed,
}

#[doc = "McpNeedsAuthStatusSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct McpNeedsAuthStatus {
    pub status: McpNeedsAuthStatusStatus,
    #[doc = "当前生效的配置来源 scope"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub scope: Option<McpNeedsAuthStatusScope>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = core_wire::openapi_support::singleton_const)]
pub enum McpNeedsClientRegistrationStatusStatus {
    #[serde(rename = "needs_client_registration")]
    NeedsClientRegistration,
}

#[doc = "当前生效的配置来源 scope"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum McpNeedsClientRegistrationStatusScope {
    #[serde(rename = "local")]
    Local,
    #[serde(rename = "project")]
    Project,
    #[serde(rename = "additional")]
    Additional,
    #[serde(rename = "user")]
    User,
    #[serde(rename = "dynamic")]
    Dynamic,
    #[serde(rename = "enterprise")]
    Enterprise,
    #[serde(rename = "managed")]
    Managed,
}

#[doc = "McpNeedsClientRegistrationStatusSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct McpNeedsClientRegistrationStatus {
    pub status: McpNeedsClientRegistrationStatusStatus,
    pub error: String,
    #[doc = "当前生效的配置来源 scope"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub scope: Option<McpNeedsClientRegistrationStatusScope>,
}

#[doc = "McpStatusSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(transform = core_wire::openapi_support::exclusive_union, extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(untagged)]
pub enum McpStatus {
    McpConnectedStatus(crate::responses::mcp::McpConnectedStatus),
    McpDisabledStatus(crate::responses::mcp::McpDisabledStatus),
    McpFailedStatus(crate::responses::mcp::McpFailedStatus),
    McpNeedsAuthStatus(crate::responses::mcp::McpNeedsAuthStatus),
    McpNeedsClientRegistrationStatus(crate::responses::mcp::McpNeedsClientRegistrationStatus),
}

#[doc = "McpOAuthAuthorizeResponseSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct McpOAuthAuthorizeResponse {
    #[serde(rename = "authorizationUrl")]
    pub authorization_url: String,
    #[serde(rename = "oauthState")]
    pub oauth_state: String,
}

#[doc = "McpAddResponseSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct McpAddResponse {
    pub success: bool,
    #[serde(rename = "mcpId")]
    pub mcp_id: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub version: Option<String>,
    pub name: String,
    #[schemars(extend("propertyNames" = {"type":"string"}), transform = core_wire::openapi_support::open_properties)]
    pub config: ::std::collections::BTreeMap<String, ::serde_json::Value>,
    #[serde(rename = "isExist")]
    pub is_exist: bool,
    #[doc = "配置写入的文件路径"]
    #[schemars(required)]
    #[serde(
        rename = "writeLocation",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub write_location: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum McpStatusDetailStatus {
    #[serde(rename = "connected")]
    Connected,
    #[serde(rename = "disabled")]
    Disabled,
    #[serde(rename = "failed")]
    Failed,
    #[serde(rename = "needs_auth")]
    NeedsAuth,
    #[serde(rename = "pending")]
    Pending,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum McpStatusDetailTransport {
    #[serde(rename = "stdio")]
    Stdio,
    #[serde(rename = "sse")]
    Sse,
    #[serde(rename = "http")]
    Http,
    #[serde(rename = "ws")]
    Ws,
    #[serde(rename = "codeagent-proxy")]
    CodeagentProxy,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct McpStatusDetailToolsItem {
    pub name: String,
    pub description: String,
    pub server: String,
    #[schemars(transform = core_wire::openapi_support::object_schema)]
    #[serde(rename = "inputSchema")]
    pub input_schema: ::serde_json::Value,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct McpStatusDetailAuth {
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub authenticated: Option<bool>,
}

#[doc = "McpStatusDetailSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct McpStatusDetail {
    pub status: McpStatusDetailStatus,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub error: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub name: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub transport: Option<McpStatusDetailTransport>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub scope: Option<String>,
    #[schemars(required, transform = core_wire::openapi_support::without_number_format)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub tool_count: Option<f64>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub tools: Option<Vec<McpStatusDetailToolsItem>>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub auth: Option<McpStatusDetailAuth>,
    #[schemars(required, extend("propertyNames" = {"type":"string"}), transform = core_wire::openapi_support::open_properties)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub config: Option<::std::collections::BTreeMap<String, ::serde_json::Value>>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub source: Option<String>,
    #[doc = "配置来源文件路径（运行时填充）"]
    #[schemars(required)]
    #[serde(
        rename = "configPath",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub config_path: Option<String>,
}

#[doc = "McpStatusDetailMapSchema"]
pub type McpStatusDetailMap =
    ::std::collections::BTreeMap<String, crate::responses::mcp::McpStatusDetail>;

#[doc = "McpStatusDetailMapSchema"]
#[derive(schemars::JsonSchema)]
#[schemars(rename = "McpStatusDetailMap", extend("$schema" = "https://json-schema.org/draft/2020-12/schema", "propertyNames" = {"type":"string"}))]
pub struct McpStatusDetailMapSchema(pub McpStatusDetailMap);

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum McpConnectResponseStatus {
    #[serde(rename = "connected")]
    Connected,
    #[serde(rename = "failed")]
    Failed,
    #[serde(rename = "needs_auth")]
    NeedsAuth,
    #[serde(rename = "pending")]
    Pending,
    #[serde(rename = "disabled")]
    Disabled,
}

#[doc = "McpConnectResponseSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct McpConnectResponse {
    pub name: String,
    pub status: McpConnectResponseStatus,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub error: Option<String>,
    #[schemars(required, transform = core_wire::openapi_support::without_number_format)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub tool_count: Option<f64>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub success: Option<bool>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum McpDisconnectResponseStatus {
    #[serde(rename = "connected")]
    Connected,
    #[serde(rename = "failed")]
    Failed,
    #[serde(rename = "needs_auth")]
    NeedsAuth,
    #[serde(rename = "pending")]
    Pending,
    #[serde(rename = "disabled")]
    Disabled,
}

#[doc = "McpDisconnectResponseSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct McpDisconnectResponse {
    pub name: String,
    pub status: McpDisconnectResponseStatus,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub error: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub success: Option<bool>,
}

#[doc = "McpKillResponseSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct McpKillResponse {
    pub success: bool,
    #[schemars(transform = core_wire::openapi_support::without_number_format)]
    pub killed: f64,
}

#[doc = "GET /mcp (`mcp.status`). 200 application/json. MCP 服务器状态"]
pub type McpStatusResponse200 = crate::responses::mcp::McpStatusDetailMap;

#[doc = "POST /mcp (`mcp.add`). 200 application/json. MCP 服务器已添加"]
pub type McpAddResponse200 = crate::responses::mcp::McpAddResponse;

#[doc = "DELETE /mcp/{name} (`mcp.remove`). 200 application/json. 已移除的 MCP 服务器"]
pub type McpRemoveResponse200 = crate::responses::mcp::DeleteResponse;

#[doc = "POST /mcp/{name}/connect (`mcp.connect`). 200 application/json. 已连接的 MCP 服务器（v1：boolean 降级）"]
pub type McpConnectResponse200V1 = core_wire::responses::instance::BooleanResponse;

#[doc = "POST /mcp/{name}/connect (`mcp.connect`). 200 application/json. 已连接的 MCP 服务器（v2：完整状态）"]
pub type McpConnectResponse200V2 = crate::responses::mcp::McpConnectResponse;

#[doc = "POST /mcp/{name}/disconnect (`mcp.disconnect`). 200 application/json. 已断开的 MCP 服务器（v1：boolean 降级）"]
pub type McpDisconnectResponse200V1 = core_wire::responses::instance::BooleanResponse;

#[doc = "POST /mcp/{name}/disconnect (`mcp.disconnect`). 200 application/json. 已断开的 MCP 服务器（v2：完整状态）"]
pub type McpDisconnectResponse200V2 = crate::responses::mcp::McpDisconnectResponse;

#[doc = "POST /mcp/kill (`mcp.kill`). 200 application/json. Killed MCP servers"]
pub type McpKillResponse200 = crate::responses::mcp::McpKillResponse;
