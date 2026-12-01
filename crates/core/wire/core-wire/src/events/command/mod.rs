#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventCommandExecutedType {
    #[serde(rename = "command.executed")]
    CommandExecuted,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventCommandExecutedProperties {
    pub name: String,
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub arguments: String,
    #[serde(rename = "messageID")]
    pub message_id: String,
    pub directory: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventCommandExecuted {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventCommandExecutedType,
    pub properties: EventCommandExecutedProperties,
}
