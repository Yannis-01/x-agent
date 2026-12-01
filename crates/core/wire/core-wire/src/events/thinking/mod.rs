#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventThinkingChangedType {
    #[serde(rename = "thinking.changed")]
    ThinkingChanged,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventThinkingChangedProperties {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "thinkingEnabled")]
    pub thinking_enabled: bool,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventThinkingChanged {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventThinkingChangedType,
    pub properties: EventThinkingChangedProperties,
}
