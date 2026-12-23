//! 命令接口的响应类型。
//!
//! 契约仓库为 v2 的 `command.detail`（`GET /command/{commandId}/detail`）定义的
//! `CommandDetailData` 只有元数据。3.2 的基线还带有 `id`、`name`、`scope` 和
//! `template`，已经确定以基线为准，所以这里定义一份完整的详情，SDK 的声明和
//! 接口的实现都用它。

use core_wire::responses::command::CommandInfoScope;
use schemars::JsonSchema;

/// v2 `command.detail` 返回的命令详情：契约定义的四个元数据字段，加上标识、
/// 名称、所在的级别和正文。没有值的字段返回 `null`，不省略。
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct CommandDetailData {
    #[doc = "命令 ID（含命名空间前缀），与请求参数 commandId 一致"]
    #[serde(rename = "commandId")]
    pub command_id: String,
    #[doc = "命令文件绝对路径，唯一标识文件的物理位置"]
    pub location: String,
    #[doc = "命令描述文本，来源优先级：frontmatter.description → Markdown 正文首行截断 100 字符 → null"]
    #[serde(deserialize_with = "core_wire::openapi_support::nullable")]
    pub description: Option<String>,
    #[doc = "命令版本号，从 Markdown frontmatter.version 读取；无版本信息时为 null"]
    #[serde(deserialize_with = "core_wire::openapi_support::nullable")]
    pub version: Option<String>,
    #[doc = "命令的标识，与命令清单里的 id 相同；没有时为 null"]
    #[schemars(required, with = "core_wire::openapi_support::Nullable<String>")]
    #[serde(deserialize_with = "core_wire::openapi_support::nullable")]
    pub id: Option<String>,
    #[doc = "命令名称"]
    pub name: String,
    #[doc = "命令所在的级别：project、global、userPlugin、projectPlugin 或 localPlugin；没有时为 null"]
    #[schemars(
        required,
        with = "core_wire::openapi_support::NullableUnion<CommandInfoScope>"
    )]
    #[serde(deserialize_with = "core_wire::openapi_support::nullable")]
    pub scope: Option<CommandInfoScope>,
    #[doc = "命令的正文，不含文件头；没有时为 null"]
    #[schemars(required, with = "core_wire::openapi_support::Nullable<String>")]
    #[serde(deserialize_with = "core_wire::openapi_support::nullable")]
    pub template: Option<String>,
}

/// v2 `command.detail` 的 200 响应：命令文件不存在时为 `null`。
pub type CommandDetailResponse = Option<CommandDetailData>;

/// [`CommandDetailResponse`] 的 OpenAPI 形状：命令详情对象与 `null` 的联合。
/// SDK 的声明用它生成接口文档，与契约仓库里同名类型的做法相同。
#[derive(JsonSchema)]
pub struct CommandDetailResponseSchema(
    #[schemars(with = "core_wire::openapi_support::NullableUnion<CommandDetailData>")]
    pub  CommandDetailResponse,
);
