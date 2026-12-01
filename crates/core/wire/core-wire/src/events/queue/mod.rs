#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventQueueStatusChangedType {
    #[serde(rename = "queue.status_changed")]
    QueueStatusChanged,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventQueueStatusChangedProperties {
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "queueCount")]
    pub queue_count: f64,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "estimatedWaitSeconds")]
    pub estimated_wait_seconds: f64,
    #[schemars(required)]
    #[serde(
        rename = "sessionID",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub session_id: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventQueueStatusChanged {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventQueueStatusChangedType,
    pub properties: EventQueueStatusChangedProperties,
}
