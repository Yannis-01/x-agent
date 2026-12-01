#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(untagged)]
pub enum FindFilesQueryDirs {
    Variant1(Vec<String>),
    Variant2(String),
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum FindFilesQueryType {
    #[serde(rename = "file")]
    File,
    #[serde(rename = "directory")]
    Directory,
}

#[doc = "GET /find/file (`find.files`)."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct FindFilesQuery {
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub directory: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub workspace: Option<String>,
    pub query: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub dirs: Option<FindFilesQueryDirs>,
    #[schemars(required)]
    #[serde(
        rename = "type",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub field_type: Option<FindFilesQueryType>,
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("default" = 10, "minimum" = 1, "maximum" = 200))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub limit: Option<i64>,
}
