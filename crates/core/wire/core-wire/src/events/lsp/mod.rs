#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventLspUpdatedType {
    #[serde(rename = "lsp.updated")]
    LspUpdated,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::implicit_type)]
pub enum EventLspUpdatedPropertiesStatus {
    #[serde(rename = "initialized")]
    Initialized,
    #[serde(rename = "reinitializing")]
    Reinitializing,
    #[serde(rename = "shutdown")]
    Shutdown,
    #[serde(rename = "failed")]
    Failed,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventLspUpdatedProperties {
    pub status: EventLspUpdatedPropertiesStatus,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub error: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventLspUpdated {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventLspUpdatedType,
    pub properties: EventLspUpdatedProperties,
}
