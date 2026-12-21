#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = core_wire::openapi_support::singleton_const)]
pub enum McpConfigStdioType {
    #[serde(rename = "stdio")]
    Stdio,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = core_wire::openapi_support::implicit_additional_properties)]
pub struct McpConfigStdioToolsItem {
    pub name: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub description: Option<String>,
    #[schemars(transform = core_wire::openapi_support::object_schema)]
    pub input_schema: ::serde_json::Value,
    pub enabled: bool,
    #[serde(
        flatten,
        serialize_with = "McpConfigStdioToolsItem::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl McpConfigStdioToolsItem {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        core_wire::openapi_support::serialize_additional_properties(
            fields,
            &["name", "description", "input_schema", "enabled"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for McpConfigStdioToolsItem {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("McpConfigStdioToolsItem")
            .field("name", &self.name)
            .field("description", &self.description)
            .field("input_schema", &self.input_schema)
            .field("enabled", &self.enabled)
            .finish_non_exhaustive()
    }
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct McpConfigStdio {
    #[serde(rename = "type")]
    pub field_type: McpConfigStdioType,
    pub command: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub args: Option<Vec<String>>,
    #[schemars(required, extend("propertyNames" = {"type":"string"}))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub env: Option<::std::collections::BTreeMap<String, String>>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub tools: Option<Vec<McpConfigStdioToolsItem>>,
}
impl ::std::fmt::Debug for McpConfigStdio {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("McpConfigStdio")
            .field("field_type", &self.field_type)
            .field("command", &self.command)
            .field("args", &self.args)
            .field("tools", &self.tools)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = core_wire::openapi_support::singleton_const)]
pub enum McpConfigHttpType {
    #[serde(rename = "http")]
    Http,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = core_wire::openapi_support::implicit_additional_properties)]
pub struct McpConfigHttpToolsItem {
    pub name: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub description: Option<String>,
    #[schemars(transform = core_wire::openapi_support::object_schema)]
    pub input_schema: ::serde_json::Value,
    pub enabled: bool,
    #[serde(
        flatten,
        serialize_with = "McpConfigHttpToolsItem::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl McpConfigHttpToolsItem {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        core_wire::openapi_support::serialize_additional_properties(
            fields,
            &["name", "description", "input_schema", "enabled"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for McpConfigHttpToolsItem {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("McpConfigHttpToolsItem")
            .field("name", &self.name)
            .field("description", &self.description)
            .field("input_schema", &self.input_schema)
            .field("enabled", &self.enabled)
            .finish_non_exhaustive()
    }
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct McpConfigHttp {
    #[serde(rename = "type")]
    pub field_type: McpConfigHttpType,
    pub url: String,
    #[schemars(required, extend("propertyNames" = {"type":"string"}))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub headers: Option<::std::collections::BTreeMap<String, String>>,
    #[schemars(required, extend("propertyNames" = {"type":"string"}), transform = core_wire::openapi_support::open_properties)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub oauth: Option<::std::collections::BTreeMap<String, ::serde_json::Value>>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub tools: Option<Vec<McpConfigHttpToolsItem>>,
}
impl ::std::fmt::Debug for McpConfigHttp {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("McpConfigHttp")
            .field("field_type", &self.field_type)
            .field("url", &self.url)
            .field("oauth", &self.oauth)
            .field("tools", &self.tools)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = core_wire::openapi_support::singleton_const)]
pub enum McpConfigSseType {
    #[serde(rename = "sse")]
    Sse,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = core_wire::openapi_support::implicit_additional_properties)]
pub struct McpConfigSseToolsItem {
    pub name: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub description: Option<String>,
    #[schemars(transform = core_wire::openapi_support::object_schema)]
    pub input_schema: ::serde_json::Value,
    pub enabled: bool,
    #[serde(
        flatten,
        serialize_with = "McpConfigSseToolsItem::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl McpConfigSseToolsItem {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        core_wire::openapi_support::serialize_additional_properties(
            fields,
            &["name", "description", "input_schema", "enabled"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for McpConfigSseToolsItem {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("McpConfigSseToolsItem")
            .field("name", &self.name)
            .field("description", &self.description)
            .field("input_schema", &self.input_schema)
            .field("enabled", &self.enabled)
            .finish_non_exhaustive()
    }
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct McpConfigSse {
    #[serde(rename = "type")]
    pub field_type: McpConfigSseType,
    pub url: String,
    #[schemars(required, extend("propertyNames" = {"type":"string"}))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub headers: Option<::std::collections::BTreeMap<String, String>>,
    #[schemars(required, extend("propertyNames" = {"type":"string"}), transform = core_wire::openapi_support::open_properties)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub oauth: Option<::std::collections::BTreeMap<String, ::serde_json::Value>>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub tools: Option<Vec<McpConfigSseToolsItem>>,
}
impl ::std::fmt::Debug for McpConfigSse {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("McpConfigSse")
            .field("field_type", &self.field_type)
            .field("url", &self.url)
            .field("oauth", &self.oauth)
            .field("tools", &self.tools)
            .finish_non_exhaustive()
    }
}

#[doc = "McpConfigSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(transform = core_wire::openapi_support::exclusive_union, extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(untagged)]
pub enum McpConfig {
    Stdio(McpConfigStdio),
    Http(McpConfigHttp),
    Sse(McpConfigSse),
}

#[doc = "从 AI Market 添加"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = core_wire::openapi_support::singleton_const)]
pub enum McpAddRequestMarketSource {
    #[serde(rename = "market")]
    Market,
}

#[doc = "配置写入的 scope，默认 local"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum McpAddRequestMarketScope {
    #[serde(rename = "local")]
    Local,
    #[serde(rename = "project")]
    Project,
    #[serde(rename = "user")]
    User,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct McpAddRequestMarket {
    #[doc = "从 AI Market 添加"]
    pub source: McpAddRequestMarketSource,
    #[doc = "MCP 服务 ID，支持 id@version 格式"]
    #[serde(rename = "mcpId")]
    pub mcp_id: String,
    #[doc = "MCP 版本，优先级高于 @version"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub version: Option<String>,
    #[doc = "配置写入的 scope，默认 local"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub scope: Option<McpAddRequestMarketScope>,
    #[doc = "自定义 MCP 服务器名称，默认使用 mcpId"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub name: Option<String>,
    #[doc = "是否覆盖已存在的同名配置，默认 true"]
    #[schemars(required)]
    #[serde(
        rename = "isOverWrite",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub is_over_write: Option<bool>,
    #[doc = "是否持久化到磁盘，默认 true。false 时仅存内存 Map，供会话级 MCP 连接消费"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub persist: Option<bool>,
    #[doc = "会话 ID，persist=false 时作为内存 Map 的 key，消费后自动清除"]
    #[schemars(required)]
    #[serde(
        rename = "sessionId",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub session_id: Option<String>,
}

#[doc = "手动传入完整 MCP 配置"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = core_wire::openapi_support::singleton_const)]
pub enum McpAddRequestConfigSource {
    #[serde(rename = "config")]
    Config,
}

#[doc = "配置写入的 scope，默认 project"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum McpAddRequestConfigScope {
    #[serde(rename = "local")]
    Local,
    #[serde(rename = "project")]
    Project,
    #[serde(rename = "user")]
    User,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct McpAddRequestConfig {
    #[doc = "手动传入完整 MCP 配置"]
    pub source: McpAddRequestConfigSource,
    #[doc = "MCP 服务器名称"]
    pub name: String,
    #[doc = "完整 MCP 配置（stdio/http/sse）"]
    pub config: crate::requests::mcp::McpConfig,
    #[doc = "配置写入的 scope，默认 project"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub scope: Option<McpAddRequestConfigScope>,
    #[doc = "是否覆盖已存在的同名配置，默认 true"]
    #[schemars(required)]
    #[serde(
        rename = "isOverWrite",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub is_over_write: Option<bool>,
    #[doc = "是否持久化到磁盘，默认 true。false 时仅存内存 Map，供会话级 MCP 连接消费"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub persist: Option<bool>,
    #[doc = "会话 ID，persist=false 时作为内存 Map 的 key，消费后自动清除"]
    #[schemars(required)]
    #[serde(
        rename = "sessionId",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub session_id: Option<String>,
}

#[doc = "McpAddRequestSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(transform = core_wire::openapi_support::exclusive_union, extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(untagged)]
pub enum McpAddRequest {
    Market(McpAddRequestMarket),
    Config(McpAddRequestConfig),
}

#[doc = "GET /mcp (`mcp.status`)."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct McpStatusQuery {
    #[doc = "项目目录路径，用于确定配置写入位置"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub directory: Option<String>,
    #[doc = "工作区 ID，用于解析项目目录（directory 优先）"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub workspace: Option<String>,
}

#[doc = "POST /mcp (`mcp.add`)."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct McpAddQuery {
    #[doc = "项目目录路径，用于确定配置写入位置"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub directory: Option<String>,
    #[doc = "工作区 ID，用于解析项目目录（directory 优先）"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub workspace: Option<String>,
}

#[doc = "POST /mcp (`mcp.add`)."]
pub type McpAddBody = crate::requests::mcp::McpAddRequest;

#[doc = "DELETE /mcp/{name} (`mcp.remove`)."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct McpRemovePath {
    pub name: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum McpRemoveQueryScope {
    #[serde(rename = "opencode")]
    OpenCode,
    #[serde(rename = "local")]
    Local,
    #[serde(rename = "project")]
    Project,
    #[serde(rename = "user")]
    User,
}

#[doc = "DELETE /mcp/{name} (`mcp.remove`)."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct McpRemoveQuery {
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub scope: Option<McpRemoveQueryScope>,
    #[doc = "项目目录路径，用于确定配置写入位置"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub directory: Option<String>,
    #[doc = "工作区 ID，用于解析项目目录（directory 优先）"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub workspace: Option<String>,
}

#[doc = "POST /mcp/{name}/connect (`mcp.connect`)."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct McpConnectPath {
    pub name: String,
}

#[doc = "POST /mcp/{name}/connect (`mcp.connect`)."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct McpConnectQuery {
    #[doc = "项目目录路径，用于确定配置写入位置"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub directory: Option<String>,
    #[doc = "工作区 ID，用于解析项目目录（directory 优先）"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub workspace: Option<String>,
}

#[doc = "POST /mcp/{name}/disconnect (`mcp.disconnect`)."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct McpDisconnectPath {
    pub name: String,
}

#[doc = "POST /mcp/{name}/disconnect (`mcp.disconnect`)."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct McpDisconnectQuery {
    #[doc = "项目目录路径，用于确定配置写入位置"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub directory: Option<String>,
    #[doc = "工作区 ID，用于解析项目目录（directory 优先）"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub workspace: Option<String>,
}
