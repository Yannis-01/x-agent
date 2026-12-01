#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventBackgroundToolTaskStartedType {
    #[serde(rename = "background-tool-result.started")]
    BackgroundToolResultStarted,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventBackgroundToolTaskStartedProperties {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub task_id: String,
    pub original_tool_use_id: String,
    pub tool_name: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub server_name: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub assistant_message_id: Option<String>,
    pub started_at: String,
    pub backgrounded_at: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventBackgroundToolTaskStarted {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventBackgroundToolTaskStartedType,
    pub properties: EventBackgroundToolTaskStartedProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventBackgroundToolResultType {
    #[serde(rename = "background-tool-result.completed")]
    BackgroundToolResultCompleted,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::implicit_type)]
pub enum EventBackgroundToolResultPropertiesStatus {
    #[serde(rename = "completed")]
    Completed,
    #[serde(rename = "failed")]
    Failed,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventBackgroundToolResultProperties {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub task_id: String,
    pub original_tool_use_id: String,
    pub tool_name: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub server_name: Option<String>,
    pub status: EventBackgroundToolResultPropertiesStatus,
    pub is_error: bool,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub result_content: Option<::std::collections::BTreeMap<String, ::serde_json::Value>>,
    pub completed_at: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub duration_ms: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventBackgroundToolResult {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventBackgroundToolResultType,
    pub properties: EventBackgroundToolResultProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventBackgroundToolTaskTerminatedType {
    #[serde(rename = "background-tool-result.terminated")]
    BackgroundToolResultTerminated,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::implicit_type)]
pub enum EventBackgroundToolTaskTerminatedPropertiesStatus {
    #[serde(rename = "canceled")]
    Canceled,
    #[serde(rename = "cancel_failed")]
    CancelFailed,
    #[serde(rename = "abandoned_by_rewind")]
    AbandonedByRewind,
    #[serde(rename = "expired_on_session_exit")]
    ExpiredOnSessionExit,
    #[serde(rename = "completed_after_cancel_suppressed")]
    CompletedAfterCancelSuppressed,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventBackgroundToolTaskTerminatedProperties {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub task_id: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub original_tool_use_id: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub tool_name: Option<String>,
    pub status: EventBackgroundToolTaskTerminatedPropertiesStatus,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub summary: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventBackgroundToolTaskTerminated {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventBackgroundToolTaskTerminatedType,
    pub properties: EventBackgroundToolTaskTerminatedProperties,
}
