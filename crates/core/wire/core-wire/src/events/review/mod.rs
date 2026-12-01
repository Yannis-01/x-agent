#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventReviewProgressWorkerStartedType {
    #[serde(rename = "review.progress.worker.started")]
    ReviewProgressWorkerStarted,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventReviewProgressWorkerStartedProperties {
    #[serde(rename = "reviewId")]
    pub review_id: String,
    pub worker: String,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "startedAt")]
    pub started_at: f64,
    #[serde(rename = "outputPath")]
    pub output_path: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventReviewProgressWorkerStarted {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventReviewProgressWorkerStartedType,
    pub properties: EventReviewProgressWorkerStartedProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventReviewProgressWorkerActivityType {
    #[serde(rename = "review.progress.worker.activity")]
    ReviewProgressWorkerActivity,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::implicit_type)]
pub enum EventReviewProgressWorkerActivityPropertiesActivityKind {
    #[serde(rename = "tool")]
    Tool,
    #[serde(rename = "text")]
    Text,
    #[serde(rename = "status")]
    Status,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::implicit_type)]
pub enum EventReviewProgressWorkerActivityPropertiesActivityTone {
    #[serde(rename = "muted")]
    Muted,
    #[serde(rename = "normal")]
    Normal,
    #[serde(rename = "success")]
    Success,
    #[serde(rename = "error")]
    Error,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventReviewProgressWorkerActivityPropertiesActivity {
    pub kind: EventReviewProgressWorkerActivityPropertiesActivityKind,
    pub label: String,
    pub text: String,
    #[serde(rename = "toolName")]
    pub tool_name: String,
    pub tone: EventReviewProgressWorkerActivityPropertiesActivityTone,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventReviewProgressWorkerActivityProperties {
    #[serde(rename = "reviewId")]
    pub review_id: String,
    pub worker: String,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "occurredAt")]
    pub occurred_at: f64,
    pub activity: EventReviewProgressWorkerActivityPropertiesActivity,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventReviewProgressWorkerActivity {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventReviewProgressWorkerActivityType,
    pub properties: EventReviewProgressWorkerActivityProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventReviewProgressWorkerFinishedType {
    #[serde(rename = "review.progress.worker.finished")]
    ReviewProgressWorkerFinished,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventReviewProgressWorkerFinishedProperties {
    #[serde(rename = "reviewId")]
    pub review_id: String,
    pub worker: String,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "completedAt")]
    pub completed_at: f64,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "durationMs")]
    pub duration_ms: f64,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "messageCount")]
    pub message_count: f64,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventReviewProgressWorkerFinished {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventReviewProgressWorkerFinishedType,
    pub properties: EventReviewProgressWorkerFinishedProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventReviewProgressWorkerFailedType {
    #[serde(rename = "review.progress.worker.failed")]
    ReviewProgressWorkerFailed,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventReviewProgressWorkerFailedProperties {
    #[serde(rename = "reviewId")]
    pub review_id: String,
    pub worker: String,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "completedAt")]
    pub completed_at: f64,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "durationMs")]
    pub duration_ms: f64,
    pub message: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventReviewProgressWorkerFailed {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventReviewProgressWorkerFailedType,
    pub properties: EventReviewProgressWorkerFailedProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventReviewProgressMergeStartedType {
    #[serde(rename = "review.progress.merge.started")]
    ReviewProgressMergeStarted,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventReviewProgressMergeStartedProperties {
    #[serde(rename = "reviewId")]
    pub review_id: String,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "startedAt")]
    pub started_at: f64,
    #[serde(rename = "mergedFindingsPath")]
    pub merged_findings_path: String,
    #[serde(rename = "mergedReportPath")]
    pub merged_report_path: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventReviewProgressMergeStarted {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventReviewProgressMergeStartedType,
    pub properties: EventReviewProgressMergeStartedProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventReviewProgressMergeFinishedType {
    #[serde(rename = "review.progress.merge.finished")]
    ReviewProgressMergeFinished,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventReviewProgressMergeFinishedProperties {
    #[serde(rename = "reviewId")]
    pub review_id: String,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "completedAt")]
    pub completed_at: f64,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "durationMs")]
    pub duration_ms: f64,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "findingCount")]
    pub finding_count: f64,
    #[schemars(required)]
    #[serde(
        rename = "mergedFindingsPath",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub merged_findings_path: Option<String>,
    #[schemars(required)]
    #[serde(
        rename = "mergedReportPath",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub merged_report_path: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventReviewProgressMergeFinished {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventReviewProgressMergeFinishedType,
    pub properties: EventReviewProgressMergeFinishedProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventReviewProgressReviewDirectCompleteType {
    #[serde(rename = "review.progress.review.direct_complete")]
    ReviewProgressReviewDirectComplete,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventReviewProgressReviewDirectCompleteProperties {
    #[serde(rename = "reviewId")]
    pub review_id: String,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "completedAt")]
    pub completed_at: f64,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventReviewProgressReviewDirectComplete {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventReviewProgressReviewDirectCompleteType,
    pub properties: EventReviewProgressReviewDirectCompleteProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventReviewProgressReviewCompletedType {
    #[serde(rename = "review.progress.review.completed")]
    ReviewProgressReviewCompleted,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventReviewProgressReviewCompletedProperties {
    #[serde(rename = "reviewId")]
    pub review_id: String,
    #[serde(rename = "sessionId")]
    pub session_id: String,
    #[serde(rename = "markdownReport")]
    pub markdown_report: String,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "durationMs")]
    pub duration_ms: f64,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventReviewProgressReviewCompleted {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventReviewProgressReviewCompletedType,
    pub properties: EventReviewProgressReviewCompletedProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventReviewProgressReviewFailedType {
    #[serde(rename = "review.progress.review.failed")]
    ReviewProgressReviewFailed,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventReviewProgressReviewFailedProperties {
    #[serde(rename = "reviewId")]
    pub review_id: String,
    #[serde(rename = "sessionId")]
    pub session_id: String,
    pub message: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventReviewProgressReviewFailed {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventReviewProgressReviewFailedType,
    pub properties: EventReviewProgressReviewFailedProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventReviewProgressReviewCancelledType {
    #[serde(rename = "review.progress.review.cancelled")]
    ReviewProgressReviewCancelled,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventReviewProgressReviewCancelledProperties {
    #[serde(rename = "reviewId")]
    pub review_id: String,
    #[serde(rename = "sessionId")]
    pub session_id: String,
    pub message: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventReviewProgressReviewCancelled {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventReviewProgressReviewCancelledType,
    pub properties: EventReviewProgressReviewCancelledProperties,
}
