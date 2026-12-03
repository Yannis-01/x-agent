#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct PluginAddResponse {
    #[doc = "是否成功"]
    pub success: bool,
    #[doc = "附加信息"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub message: Option<String>,
    #[doc = "安装的版本号"]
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
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct PluginRemoveResponse {
    #[doc = "是否成功"]
    pub success: bool,
    #[doc = "提示信息"]
    pub message: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct PluginListItem {
    #[doc = "插件 ID（name@marketplace 格式）"]
    pub id: String,
    #[doc = "插件显示名称"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub name: Option<String>,
    #[doc = "插件所属 marketplace 名称（builtin/inline/claude/裸名等非市场来源为 undefined）"]
    #[schemars(required)]
    #[serde(
        rename = "marketplaceName",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub marketplace_name: Option<String>,
    #[doc = "版本号"]
    pub version: String,
    #[doc = "安装作用域"]
    pub scope: String,
    #[doc = "是否启用"]
    pub enabled: bool,
    #[doc = "是否内置插件"]
    #[schemars(required)]
    #[serde(
        rename = "isBuiltin",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub is_builtin: Option<bool>,
    #[doc = "安装路径"]
    #[serde(rename = "installPath")]
    pub install_path: String,
    #[doc = "安装时间（ISO 8601）"]
    #[schemars(required)]
    #[serde(
        rename = "installedAt",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub installed_at: Option<String>,
    #[doc = "最后更新时间（ISO 8601）"]
    #[schemars(required)]
    #[serde(
        rename = "lastUpdated",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub last_updated: Option<String>,
    #[doc = "项目路径（project/local scope 时）"]
    #[schemars(required)]
    #[serde(
        rename = "projectPath",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub project_path: Option<String>,
    #[doc = "MCP 服务名称列表"]
    #[schemars(required)]
    #[serde(
        rename = "mcpServers",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub mcp_servers: Option<Vec<String>>,
    #[doc = "错误信息（加载失败时）"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub errors: Option<Vec<String>>,
}

pub type PluginListResponse = Vec<crate::responses::plugin::PluginListItem>;

#[derive(schemars::JsonSchema)]
#[schemars(rename = "PluginListResponse", extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
pub struct PluginListResponseSchema(pub PluginListResponse);

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct PluginComponents {
    #[doc = "skill ID 列表"]
    pub skills: Vec<String>,
    #[doc = "hook 名称列表"]
    pub hooks: Vec<String>,
    #[doc = "MCP 服务名称列表"]
    #[serde(rename = "mcpServers")]
    pub mcp_servers: Vec<String>,
    #[doc = "命令名称列表"]
    pub commands: Vec<String>,
    #[doc = "agent 名称列表"]
    pub agents: Vec<String>,
    #[doc = "输出样式名称列表"]
    #[serde(rename = "outputStyles")]
    pub output_styles: Vec<String>,
    #[doc = "workflow 名称列表"]
    pub workflows: Vec<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct PluginDetailResponseAuthorVariant1 {
    pub name: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub email: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub url: Option<String>,
}

#[doc = "作者信息（对象或字符串）"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(untagged)]
pub enum PluginDetailResponseAuthor {
    Variant1(PluginDetailResponseAuthorVariant1),
    Variant2(String),
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct PluginDetailResponse {
    #[doc = "插件 ID（name@marketplace 格式）"]
    pub id: String,
    #[doc = "插件显示名称"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub name: Option<String>,
    #[doc = "版本号"]
    pub version: String,
    #[doc = "插件描述"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub description: Option<String>,
    #[doc = "作者信息（对象或字符串）"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub author: Option<PluginDetailResponseAuthor>,
    #[doc = "安装作用域"]
    pub scope: String,
    #[doc = "是否启用"]
    pub enabled: bool,
    #[doc = "是否内置插件"]
    #[schemars(required)]
    #[serde(
        rename = "isBuiltin",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub is_builtin: Option<bool>,
    #[doc = "安装路径"]
    #[serde(rename = "installPath")]
    pub install_path: String,
    #[doc = "安装时间（ISO 8601）"]
    #[schemars(required)]
    #[serde(
        rename = "installedAt",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub installed_at: Option<String>,
    #[doc = "最后更新时间（ISO 8601）"]
    #[schemars(required)]
    #[serde(
        rename = "lastUpdated",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub last_updated: Option<String>,
    #[doc = "项目路径（project/local scope 时）"]
    #[schemars(required)]
    #[serde(
        rename = "projectPath",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub project_path: Option<String>,
    #[doc = "Git 提交 SHA"]
    #[schemars(required)]
    #[serde(
        rename = "gitCommitSha",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub git_commit_sha: Option<String>,
    #[doc = "MCP 服务名称列表"]
    #[schemars(required)]
    #[serde(
        rename = "mcpServers",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub mcp_servers: Option<Vec<String>>,
    #[doc = "组件清单"]
    pub components: crate::responses::plugin::PluginComponents,
    #[doc = "错误信息"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub errors: Option<Vec<String>>,
}

#[doc = "GET /plugin (`plugin.list`). 200 application/json. 已安装插件列表"]
pub type PluginListResponse200 = crate::responses::plugin::PluginListResponse;

#[doc = "GET /plugin/{pluginId} (`plugin.detail`). 200 application/json. 插件详情"]
pub type PluginDetailResponse200 = crate::responses::plugin::PluginDetailResponse;

#[doc = "DELETE /plugin/{pluginId} (`plugin.remove`). 200 application/json. 卸载结果"]
pub type PluginRemoveResponse200 = crate::responses::plugin::PluginRemoveResponse;

#[doc = "POST /plugin/add (`plugin.add`). 200 application/json. 安装结果"]
pub type PluginAddResponse200 = crate::responses::plugin::PluginAddResponse;
