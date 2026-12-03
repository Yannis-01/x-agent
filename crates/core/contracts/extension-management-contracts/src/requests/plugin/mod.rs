#[doc = "安装作用域，默认 user。project/local 时需提供 directory"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum PluginAddRequestScope {
    #[serde(rename = "user")]
    User,
    #[serde(rename = "project")]
    Project,
    #[serde(rename = "local")]
    Local,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(transform = core_wire::openapi_support::implicit_additional_properties, extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
pub struct PluginAddRequest {
    #[doc = "插件 ID（纯名称，不含 @version）"]
    #[serde(rename = "pluginId")]
    pub plugin_id: String,
    #[doc = "市场标识（如 aimarket）。不传时服务端搜索所有已配置市场"]
    #[schemars(required)]
    #[serde(
        rename = "marketplaceId",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub marketplace_id: Option<String>,
    #[doc = "插件版本号，可选"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub version: Option<String>,
    #[doc = "安装作用域，默认 user。project/local 时需提供 directory"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub scope: Option<PluginAddRequestScope>,
    #[doc = "目标工作目录绝对路径，仅 project/local scope 生效"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub directory: Option<String>,
    #[doc = "工作区 ID，间接解析目录（directory 优先）"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub workspace: Option<String>,
    #[serde(
        flatten,
        serialize_with = "PluginAddRequest::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl PluginAddRequest {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        core_wire::openapi_support::serialize_additional_properties(
            fields,
            &[
                "pluginId",
                "marketplaceId",
                "version",
                "scope",
                "directory",
                "workspace",
            ],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for PluginAddRequest {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("PluginAddRequest")
            .field("plugin_id", &self.plugin_id)
            .field("marketplace_id", &self.marketplace_id)
            .field("version", &self.version)
            .field("scope", &self.scope)
            .field("directory", &self.directory)
            .field("workspace", &self.workspace)
            .finish_non_exhaustive()
    }
}

#[doc = "按安装作用域筛选"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum PluginListQueryScope {
    #[serde(rename = "user")]
    User,
    #[serde(rename = "project")]
    Project,
    #[serde(rename = "local")]
    Local,
    #[serde(rename = "managed")]
    Managed,
    #[serde(rename = "additional")]
    Additional,
}

#[doc = "按加载状态筛选"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum PluginListQueryStatus {
    #[serde(rename = "enabled")]
    Enabled,
    #[serde(rename = "disabled")]
    Disabled,
    #[serde(rename = "failed")]
    Failed,
}

#[doc = "GET /plugin (`plugin.list`)."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct PluginListQuery {
    #[doc = "模糊匹配 pluginId 和 name"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub search: Option<String>,
    #[doc = "按安装作用域筛选"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub scope: Option<PluginListQueryScope>,
    #[doc = "按加载状态筛选"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub status: Option<PluginListQueryStatus>,
    #[doc = "目标工作目录绝对路径，用于过滤 project/local scope 的插件"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub directory: Option<String>,
    #[doc = "工作区 ID，间接解析目录（directory 优先）"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub workspace: Option<String>,
    #[doc = "true=仅内置插件，false=仅用户安装插件"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub builtin: Option<bool>,
}

#[doc = "GET /plugin/{pluginId} (`plugin.detail`)."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct PluginDetailPath {
    #[serde(rename = "pluginId")]
    pub plugin_id: String,
}

#[doc = "按安装作用域筛选"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum PluginDetailQueryScope {
    #[serde(rename = "user")]
    User,
    #[serde(rename = "project")]
    Project,
    #[serde(rename = "local")]
    Local,
}

#[doc = "GET /plugin/{pluginId} (`plugin.detail`)."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct PluginDetailQuery {
    #[doc = "按安装作用域筛选"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub scope: Option<PluginDetailQueryScope>,
    #[doc = "项目目录（SDK client 传入，当前未用于详情查询逻辑）"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub directory: Option<String>,
    #[doc = "工作区 ID，间接解析目录（directory 优先）"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub workspace: Option<String>,
}

#[doc = "DELETE /plugin/{pluginId} (`plugin.remove`)."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct PluginRemovePath {
    #[serde(rename = "pluginId")]
    pub plugin_id: String,
}

#[doc = "卸载作用域，默认从安装元数据自动推断"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum PluginRemoveQueryScope {
    #[serde(rename = "user")]
    User,
    #[serde(rename = "project")]
    Project,
    #[serde(rename = "local")]
    Local,
}

#[doc = "DELETE /plugin/{pluginId} (`plugin.remove`)."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct PluginRemoveQuery {
    #[doc = "卸载作用域，默认从安装元数据自动推断"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub scope: Option<PluginRemoveQueryScope>,
    #[doc = "是否保留插件数据目录，默认 false（删除数据）"]
    #[schemars(required)]
    #[serde(
        rename = "keepData",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub keep_data: Option<bool>,
    #[doc = "目标工作目录绝对路径，仅 project/local scope 生效"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub directory: Option<String>,
    #[doc = "工作区 ID，间接解析目录（directory 优先）"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub workspace: Option<String>,
}

#[doc = "POST /plugin/add (`plugin.add`)."]
pub type PluginAddBody = crate::requests::plugin::PluginAddRequest;
