#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventCronTaskFiredType {
    #[serde(rename = "cron.task.fired")]
    CronTaskFired,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventCronTaskFiredProperties {
    #[schemars(required)]
    #[serde(
        rename = "sessionID",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub session_id: Option<String>,
    #[serde(rename = "taskId")]
    pub task_id: String,
    pub prompt: String,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "firedAt")]
    pub fired_at: f64,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventCronTaskFired {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventCronTaskFiredType,
    pub properties: EventCronTaskFiredProperties,
}
