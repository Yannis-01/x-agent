#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum ProviderInfoSource {
    #[serde(rename = "env")]
    Env,
    #[serde(rename = "config")]
    Config,
    #[serde(rename = "custom")]
    Custom,
    #[serde(rename = "api")]
    Api,
    #[serde(rename = "codeagent")]
    Codeagent,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline)]
#[schemars(transform = crate::openapi_support::open_properties)]
pub struct ProviderInfoModelsValue {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    pub max_context_tokens: Option<f64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    pub max_input_tokens: Option<f64>,
    #[serde(
        flatten,
        serialize_with = "ProviderInfoModelsValue::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ProviderInfoModelsValue {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["max_context_tokens", "max_input_tokens"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ProviderInfoModelsValue {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ProviderInfoModelsValue")
            .field("max_context_tokens", &self.max_context_tokens)
            .field("max_input_tokens", &self.max_input_tokens)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum ProviderInfoStatus {
    #[serde(rename = "available")]
    Available,
    #[serde(rename = "missing_auth")]
    MissingAuth,
    #[serde(rename = "disabled")]
    Disabled,
    #[serde(rename = "error")]
    Error,
}

#[doc = "ProviderInfoSchema"]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[serde(deny_unknown_fields)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
pub struct ProviderInfo {
    pub id: String,
    pub name: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    #[schemars(required)]
    pub source: Option<ProviderInfoSource>,
    pub env: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    #[schemars(required)]
    pub key: Option<String>,
    #[schemars(extend("propertyNames" = {"type":"string"}), transform = crate::openapi_support::open_properties)]
    pub options: ::std::collections::BTreeMap<String, ::serde_json::Value>,
    #[schemars(extend("propertyNames" = {"type":"string"}))]
    pub models: ::std::collections::BTreeMap<String, ProviderInfoModelsValue>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    #[schemars(required)]
    pub status: Option<ProviderInfoStatus>,
    #[serde(
        rename = "readOnly",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    #[schemars(required)]
    pub read_only: Option<bool>,
}
impl ::std::fmt::Debug for ProviderInfo {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ProviderInfo")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("source", &self.source)
            .field("options", &self.options)
            .field("models", &self.models)
            .field("status", &self.status)
            .field("read_only", &self.read_only)
            .finish_non_exhaustive()
    }
}

#[doc = "ProviderConfigProvidersResultSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
pub struct ProviderConfigProvidersResult {
    pub providers: Vec<crate::responses::config::ProviderInfo>,
    #[schemars(extend("propertyNames" = {"type":"string"}))]
    pub default: ::std::collections::BTreeMap<String, String>,
}

#[doc = "GET /config/providers (`config.providers`). 200 application/json. Provider config summary"]
pub type ConfigProvidersResponse200 = crate::responses::config::ProviderConfigProvidersResult;
