#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventComponentStatusUpdatedType {
    #[serde(rename = "component.status.updated")]
    ComponentStatusUpdated,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventComponentStatusUpdatedPropertiesUpdatesAvailableItem {
    pub name: String,
    #[serde(rename = "type")]
    pub field_type: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventComponentStatusUpdatedPropertiesAutoInstalledItem {
    pub name: String,
    #[serde(rename = "type")]
    pub field_type: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventComponentStatusUpdatedPropertiesAutoInstallFailedItem {
    pub name: String,
    #[serde(rename = "type")]
    pub field_type: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventComponentStatusUpdatedProperties {
    #[serde(rename = "updatesAvailable")]
    pub updates_available: Vec<EventComponentStatusUpdatedPropertiesUpdatesAvailableItem>,
    #[serde(rename = "autoInstalled")]
    pub auto_installed: Vec<EventComponentStatusUpdatedPropertiesAutoInstalledItem>,
    #[serde(rename = "autoInstallFailed")]
    pub auto_install_failed: Vec<EventComponentStatusUpdatedPropertiesAutoInstallFailedItem>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventComponentStatusUpdated {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventComponentStatusUpdatedType,
    pub properties: EventComponentStatusUpdatedProperties,
}
