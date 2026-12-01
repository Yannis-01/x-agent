#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum ProviderSource {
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
#[schemars(inline, transform = crate::openapi_support::open_properties)]
pub struct ProviderModelsValue {
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub max_input_tokens: Option<f64>,
    #[serde(
        flatten,
        serialize_with = "ProviderModelsValue::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ProviderModelsValue {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["max_input_tokens"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ProviderModelsValue {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ProviderModelsValue")
            .field("max_input_tokens", &self.max_input_tokens)
            .finish_non_exhaustive()
    }
}

#[doc = "ProviderResponseSchema"]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct Provider {
    pub id: String,
    pub name: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub source: Option<ProviderSource>,
    pub env: Vec<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub key: Option<String>,
    #[schemars(extend("propertyNames" = {"type":"string"}), transform = crate::openapi_support::open_properties)]
    pub options: ::std::collections::BTreeMap<String, ::serde_json::Value>,
    #[schemars(extend("propertyNames" = {"type":"string"}))]
    pub models: ::std::collections::BTreeMap<String, ProviderModelsValue>,
}
impl ::std::fmt::Debug for Provider {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("Provider")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("source", &self.source)
            .field("options", &self.options)
            .field("models", &self.models)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventProvidersRefreshedType {
    #[serde(rename = "providers.refreshed")]
    ProvidersRefreshed,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::empty_properties, transform = crate::openapi_support::empty_required)]
#[serde(deny_unknown_fields)]
pub struct EventProvidersRefreshedPropertiesDefault {}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::empty_required)]
#[serde(deny_unknown_fields)]
pub struct EventProvidersRefreshedProperties {
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub providers: Option<Vec<crate::events::providers::Provider>>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub default: Option<EventProvidersRefreshedPropertiesDefault>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventProvidersRefreshed {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventProvidersRefreshedType,
    pub properties: EventProvidersRefreshedProperties,
}
