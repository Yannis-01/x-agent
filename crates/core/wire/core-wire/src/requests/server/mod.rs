#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
pub enum ReloadScope {
    #[serde(rename = "user")]
    User,
    #[serde(rename = "project")]
    Project,
    #[serde(rename = "all")]
    All,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
pub enum ReloadExtensionType {
    #[serde(rename = "skills")]
    Skills,
    #[serde(rename = "commands")]
    Commands,
    #[serde(rename = "agents")]
    Agents,
    #[serde(rename = "extensions")]
    Extensions,
    #[serde(rename = "mcp")]
    Mcp,
    #[serde(rename = "plugins")]
    Plugins,
}

#[doc = "ReloadRequestSchema"]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(transform = crate::openapi_support::implicit_additional_properties, extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
pub struct ReloadRequest {
    #[schemars(with = "crate::requests::server::ReloadScope", extend("default" = "all"))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub scope: Option<crate::requests::server::ReloadScope>,
    #[schemars(required, extend("minItems" = 1))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub types: Option<Vec<crate::requests::server::ReloadExtensionType>>,
    #[serde(
        flatten,
        serialize_with = "ReloadRequest::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ReloadRequest {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["scope", "types"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ReloadRequest {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ReloadRequest")
            .field("scope", &self.scope)
            .field("types", &self.types)
            .finish_non_exhaustive()
    }
}

#[doc = "POST /server/reload (`server.reload`)."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ServerReloadQuery {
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
}

#[doc = "POST /server/reload (`server.reload`)."]
pub type ServerReloadBody = crate::requests::server::ReloadRequest;
