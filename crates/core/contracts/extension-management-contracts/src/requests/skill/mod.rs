#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum SkillAddRequestScope {
    #[serde(rename = "user")]
    User,
    #[serde(rename = "project")]
    Project,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(transform = core_wire::openapi_support::implicit_additional_properties, extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
pub struct SkillAddRequest {
    pub id: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub version: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub scope: Option<SkillAddRequestScope>,
    #[schemars(required)]
    #[serde(
        rename = "isOverWrite",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub is_over_write: Option<bool>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub directory: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub workspace: Option<String>,
    #[serde(
        flatten,
        serialize_with = "SkillAddRequest::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl SkillAddRequest {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        core_wire::openapi_support::serialize_additional_properties(
            fields,
            &[
                "id",
                "version",
                "scope",
                "isOverWrite",
                "directory",
                "workspace",
            ],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for SkillAddRequest {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("SkillAddRequest")
            .field("id", &self.id)
            .field("version", &self.version)
            .field("scope", &self.scope)
            .field("is_over_write", &self.is_over_write)
            .field("directory", &self.directory)
            .field("workspace", &self.workspace)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum SkillRemoveRequestScope {
    #[serde(rename = "user")]
    User,
    #[serde(rename = "project")]
    Project,
    #[serde(rename = "additional")]
    Additional,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(transform = core_wire::openapi_support::implicit_additional_properties, extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
pub struct SkillRemoveRequest {
    pub id: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub scope: Option<SkillRemoveRequestScope>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub directory: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub workspace: Option<String>,
    #[serde(
        flatten,
        serialize_with = "SkillRemoveRequest::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl SkillRemoveRequest {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        core_wire::openapi_support::serialize_additional_properties(
            fields,
            &["id", "scope", "directory", "workspace"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for SkillRemoveRequest {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("SkillRemoveRequest")
            .field("id", &self.id)
            .field("scope", &self.scope)
            .field("directory", &self.directory)
            .field("workspace", &self.workspace)
            .finish_non_exhaustive()
    }
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(transform = core_wire::openapi_support::implicit_additional_properties, extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
pub struct SkillDisableRequest {
    pub id: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub directory: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub workspace: Option<String>,
    #[serde(
        flatten,
        serialize_with = "SkillDisableRequest::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl SkillDisableRequest {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        core_wire::openapi_support::serialize_additional_properties(
            fields,
            &["id", "directory", "workspace"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for SkillDisableRequest {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("SkillDisableRequest")
            .field("id", &self.id)
            .field("directory", &self.directory)
            .field("workspace", &self.workspace)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum SkillEnableRequestState {
    #[serde(rename = "name-only")]
    NameOnly,
    #[serde(rename = "user-only")]
    UserOnly,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(transform = core_wire::openapi_support::implicit_additional_properties, extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
pub struct SkillEnableRequest {
    pub id: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub state: Option<SkillEnableRequestState>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub directory: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub workspace: Option<String>,
    #[serde(
        flatten,
        serialize_with = "SkillEnableRequest::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl SkillEnableRequest {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        core_wire::openapi_support::serialize_additional_properties(
            fields,
            &["id", "state", "directory", "workspace"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for SkillEnableRequest {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("SkillEnableRequest")
            .field("id", &self.id)
            .field("state", &self.state)
            .field("directory", &self.directory)
            .field("workspace", &self.workspace)
            .finish_non_exhaustive()
    }
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(transform = core_wire::openapi_support::implicit_additional_properties, extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
pub struct SkillValidateRequest {
    #[doc = "SKILL.md 文件绝对路径"]
    #[serde(rename = "filePath")]
    pub file_path: String,
    #[serde(
        flatten,
        serialize_with = "SkillValidateRequest::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl SkillValidateRequest {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        core_wire::openapi_support::serialize_additional_properties(
            fields,
            &["filePath"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for SkillValidateRequest {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("SkillValidateRequest")
            .field("file_path", &self.file_path)
            .finish_non_exhaustive()
    }
}

#[doc = "GET /skill (`skill.list`)."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct SkillListQuery {
    #[doc = "目标工作目录的绝对路径，优先级最高"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub directory: Option<String>,
    #[doc = "工作区 ID，用于间接解析目录（directory 未提供时使用）"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub workspace: Option<String>,
    #[doc = "是否包含内置 skill（bundled），默认 false 不包含"]
    #[schemars(required)]
    #[serde(
        rename = "includeBundled",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub include_bundled: Option<bool>,
}

#[doc = "DELETE /skill (`skill.remove`)."]
pub type SkillRemoveBody = crate::requests::skill::SkillRemoveRequest;

#[doc = "POST /skill/add (`skill.add`)."]
pub type SkillAddBody = crate::requests::skill::SkillAddRequest;

#[doc = "GET /skill/exists (`skill.exists`)."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct SkillExistsQuery {
    pub id: String,
    #[schemars(required)]
    #[serde(
        rename = "isProject",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub is_project: Option<bool>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub directory: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "core_wire::openapi_support::present"
    )]
    pub workspace: Option<String>,
}

#[doc = "POST /skill/disable (`skill.disable`)."]
pub type SkillDisableBody = crate::requests::skill::SkillDisableRequest;

#[doc = "POST /skill/enable (`skill.enable`)."]
pub type SkillEnableBody = crate::requests::skill::SkillEnableRequest;

#[doc = "POST /skill/validate (`skill.validate`)."]
pub type SkillValidateBody = crate::requests::skill::SkillValidateRequest;
