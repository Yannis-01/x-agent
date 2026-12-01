#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventWorkingDirectoriesUpdatedType {
    #[serde(rename = "working_directories.updated")]
    WorkingDirectoriesUpdated,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventWorkingDirectoriesUpdatedProperties {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub directories: ::std::collections::BTreeMap<String, ::serde_json::Value>,
    pub persist: bool,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventWorkingDirectoriesUpdated {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventWorkingDirectoriesUpdatedType,
    pub properties: EventWorkingDirectoriesUpdatedProperties,
}
