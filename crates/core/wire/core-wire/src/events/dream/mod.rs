#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventDreamStartedType {
    #[serde(rename = "dream.started")]
    DreamStarted,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventDreamStartedProperties {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "operationId")]
    pub operation_id: String,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "hoursSince")]
    pub hours_since: f64,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "sessionsReviewing")]
    pub sessions_reviewing: f64,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventDreamStarted {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventDreamStartedType,
    pub properties: EventDreamStartedProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventDreamProgressType {
    #[serde(rename = "dream.progress")]
    DreamProgress,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventDreamProgressProperties {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "operationId")]
    pub operation_id: String,
    pub turns: Vec<String>,
    #[serde(rename = "filesTouched")]
    pub files_touched: Vec<String>,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "sessionsReviewing")]
    pub sessions_reviewing: f64,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventDreamProgress {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventDreamProgressType,
    pub properties: EventDreamProgressProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventDreamCompletedType {
    #[serde(rename = "dream.completed")]
    DreamCompleted,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventDreamCompletedProperties {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "operationId")]
    pub operation_id: String,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "durationMs")]
    pub duration_ms: f64,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "filesTouchedCount")]
    pub files_touched_count: f64,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "toolUseCount")]
    pub tool_use_count: f64,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventDreamCompleted {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventDreamCompletedType,
    pub properties: EventDreamCompletedProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventDreamFailedType {
    #[serde(rename = "dream.failed")]
    DreamFailed,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventDreamFailedProperties {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "operationId")]
    pub operation_id: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub error: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventDreamFailed {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventDreamFailedType,
    pub properties: EventDreamFailedProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventDreamAbortedType {
    #[serde(rename = "dream.aborted")]
    DreamAborted,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventDreamAbortedProperties {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "operationId")]
    pub operation_id: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub error: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventDreamAborted {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventDreamAbortedType,
    pub properties: EventDreamAbortedProperties,
}
