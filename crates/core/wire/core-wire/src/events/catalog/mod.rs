#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventCatalogModelUpdatedType {
    #[serde(rename = "catalog.model.updated")]
    CatalogModelUpdated,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::empty_required)]
#[serde(deny_unknown_fields)]
pub struct EventCatalogModelUpdatedProperties {
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub revision: Option<f64>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub model: Option<::std::collections::BTreeMap<String, ::serde_json::Value>>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventCatalogModelUpdated {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventCatalogModelUpdatedType,
    pub properties: EventCatalogModelUpdatedProperties,
}
