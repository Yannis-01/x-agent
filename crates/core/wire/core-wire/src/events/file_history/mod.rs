#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventFileHistoryUpdatedType {
    #[serde(rename = "file_history.updated")]
    FileHistoryUpdated,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventFileHistoryUpdatedProperties {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[schemars(required)]
    #[serde(
        rename = "fileHistory",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub file_history: Option<::std::collections::BTreeMap<String, ::serde_json::Value>>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventFileHistoryUpdated {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventFileHistoryUpdatedType,
    pub properties: EventFileHistoryUpdatedProperties,
}
