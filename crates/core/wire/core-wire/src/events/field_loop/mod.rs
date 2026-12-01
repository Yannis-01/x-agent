#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventLoopDetectedType {
    #[serde(rename = "loop.detected")]
    LoopDetected,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::implicit_type)]
pub enum EventLoopDetectedPropertiesLevel {
    #[serde(rename = "warning")]
    Warning,
    #[serde(rename = "error")]
    Error,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventLoopDetectedProperties {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub message: String,
    pub level: EventLoopDetectedPropertiesLevel,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "retryCount")]
    pub retry_count: f64,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub detail: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventLoopDetected {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventLoopDetectedType,
    pub properties: EventLoopDetectedProperties,
}
