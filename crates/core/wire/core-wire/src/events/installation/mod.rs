#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventInstallationUpdatedType {
    #[serde(rename = "installation.updated")]
    InstallationUpdated,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventInstallationUpdatedProperties {
    pub version: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventInstallationUpdated {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventInstallationUpdatedType,
    pub properties: EventInstallationUpdatedProperties,
}
