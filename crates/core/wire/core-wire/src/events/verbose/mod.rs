#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventVerboseChangedType {
    #[serde(rename = "verbose.changed")]
    VerboseChanged,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventVerboseChangedProperties {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub verbose: bool,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventVerboseChanged {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventVerboseChangedType,
    pub properties: EventVerboseChangedProperties,
}
