#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum SessionStatusIdleType {
    #[serde(rename = "idle")]
    Idle,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct SessionStatusIdle {
    #[serde(rename = "type")]
    pub field_type: SessionStatusIdleType,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        rename = "runningSubagents",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub running_subagents: Option<f64>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum SessionStatusRetryType {
    #[serde(rename = "retry")]
    Retry,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct SessionStatusRetryAction {
    pub reason: String,
    pub provider: String,
    pub title: String,
    pub message: String,
    pub label: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub link: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct SessionStatusRetry {
    #[serde(rename = "type")]
    pub field_type: SessionStatusRetryType,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    pub attempt: f64,
    pub message: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub action: Option<SessionStatusRetryAction>,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    pub next: f64,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum SessionStatusBusyType {
    #[serde(rename = "busy")]
    Busy,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct SessionStatusBusy {
    #[serde(rename = "type")]
    pub field_type: SessionStatusBusyType,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum SessionStatusRequiresActionType {
    #[serde(rename = "requires_action")]
    RequiresAction,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct SessionStatusRequiresActionDetails {
    pub tool_name: String,
    pub action_description: String,
    pub tool_use_id: String,
    pub request_id: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub input: Option<::std::collections::BTreeMap<String, ::serde_json::Value>>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct SessionStatusRequiresAction {
    #[serde(rename = "type")]
    pub field_type: SessionStatusRequiresActionType,
    pub details: SessionStatusRequiresActionDetails,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(transform = crate::openapi_support::exclusive_union)]
#[serde(untagged)]
pub enum SessionStatus {
    Idle(SessionStatusIdle),
    Retry(SessionStatusRetry),
    Busy(SessionStatusBusy),
    RequiresAction(SessionStatusRequiresAction),
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum ProviderAuthErrorName {
    #[serde(rename = "ProviderAuthError")]
    ProviderAuthError,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ProviderAuthErrorData {
    #[serde(rename = "providerID")]
    pub provider_id: String,
    pub message: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct ProviderAuthError {
    pub name: ProviderAuthErrorName,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub error_code: Option<String>,
    pub data: ProviderAuthErrorData,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum UnknownErrorName {
    #[serde(rename = "UnknownError")]
    UnknownError,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct UnknownErrorData {
    pub message: String,
    #[schemars(required)]
    #[serde(
        rename = "ref",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub field_ref: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct UnknownError {
    pub name: UnknownErrorName,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub error_code: Option<String>,
    pub data: UnknownErrorData,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum MessageOutputLengthErrorName {
    #[serde(rename = "MessageOutputLengthError")]
    MessageOutputLengthError,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct MessageOutputLengthError {
    pub name: MessageOutputLengthErrorName,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub error_code: Option<String>,
    pub data: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum MessageAbortedErrorName {
    #[serde(rename = "MessageAbortedError")]
    MessageAbortedError,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct MessageAbortedErrorData {
    pub message: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct MessageAbortedError {
    pub name: MessageAbortedErrorName,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub error_code: Option<String>,
    pub data: MessageAbortedErrorData,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum StructuredOutputErrorName {
    #[serde(rename = "StructuredOutputError")]
    StructuredOutputError,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct StructuredOutputErrorData {
    pub message: String,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    pub retries: f64,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct StructuredOutputError {
    pub name: StructuredOutputErrorName,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub error_code: Option<String>,
    pub data: StructuredOutputErrorData,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum ContextOverflowErrorName {
    #[serde(rename = "ContextOverflowError")]
    ContextOverflowError,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ContextOverflowErrorData {
    pub message: String,
    #[schemars(required)]
    #[serde(
        rename = "responseBody",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub response_body: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct ContextOverflowError {
    pub name: ContextOverflowErrorName,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub error_code: Option<String>,
    pub data: ContextOverflowErrorData,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum ApiErrorName {
    #[serde(rename = "APIError")]
    ApiError,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ApiErrorData {
    pub message: String,
    pub code: String,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        rename = "httpStatus",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub http_status: Option<f64>,
    #[schemars(required)]
    #[serde(
        rename = "isRetryable",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub is_retryable: Option<bool>,
    #[schemars(required)]
    #[serde(
        rename = "providerID",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub provider_id: Option<String>,
    #[schemars(required)]
    #[serde(
        rename = "responseHeaders",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub response_headers: Option<::std::collections::BTreeMap<String, String>>,
    #[schemars(required)]
    #[serde(
        rename = "responseBody",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub response_body: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub metadata: Option<::std::collections::BTreeMap<String, String>>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct ApiError {
    pub name: ApiErrorName,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub error_code: Option<String>,
    pub data: ApiErrorData,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum McpErrorName {
    #[serde(rename = "MCPError")]
    McpError,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct McpErrorData {
    #[serde(rename = "subType")]
    pub sub_type: String,
    #[serde(rename = "serverName")]
    pub server_name: String,
    pub message: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub reason: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(rename = "MCPError")]
#[serde(deny_unknown_fields)]
pub struct McpError {
    pub name: McpErrorName,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub error_code: Option<String>,
    pub data: McpErrorData,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum PluginErrorName {
    #[serde(rename = "PluginError")]
    PluginError,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct PluginErrorData {
    #[schemars(required)]
    #[serde(
        rename = "pluginPath",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub plugin_path: Option<String>,
    #[serde(rename = "errorType")]
    pub error_type: String,
    pub message: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct PluginError {
    pub name: PluginErrorName,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub error_code: Option<String>,
    pub data: PluginErrorData,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum CompactErrorName {
    #[serde(rename = "CompactError")]
    CompactError,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct CompactErrorData {
    #[serde(rename = "subType")]
    pub sub_type: String,
    pub message: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct CompactError {
    pub name: CompactErrorName,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub error_code: Option<String>,
    pub data: CompactErrorData,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum WorkflowAbortErrorName {
    #[serde(rename = "WorkflowAbortError")]
    WorkflowAbortError,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct WorkflowAbortErrorData {
    pub message: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub reason: Option<String>,
    #[schemars(required)]
    #[serde(
        rename = "workflowId",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub workflow_id: Option<String>,
    #[schemars(required)]
    #[serde(
        rename = "agentKey",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub agent_key: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct WorkflowAbortError {
    pub name: WorkflowAbortErrorName,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub error_code: Option<String>,
    pub data: WorkflowAbortErrorData,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum ConnectionErrorName {
    #[serde(rename = "ConnectionError")]
    ConnectionError,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConnectionErrorData {
    pub message: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub code: Option<String>,
    #[schemars(required)]
    #[serde(
        rename = "providerID",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub provider_id: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct ConnectionError {
    pub name: ConnectionErrorName,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub error_code: Option<String>,
    pub data: ConnectionErrorData,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum SessionRequestErrorName {
    #[serde(rename = "SessionRequestError")]
    SessionRequestError,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct SessionRequestErrorData {
    pub code: String,
    pub message: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct SessionRequestError {
    pub name: SessionRequestErrorName,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub error_code: Option<String>,
    pub data: SessionRequestErrorData,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventSessionCreatedType {
    #[serde(rename = "session.created")]
    SessionCreated,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventSessionCreatedProperties {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub info: crate::responses::session::Session,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventSessionCreated {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventSessionCreatedType,
    pub properties: EventSessionCreatedProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventSessionUpdatedType {
    #[serde(rename = "session.updated")]
    SessionUpdated,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventSessionUpdatedProperties {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub info: crate::responses::session::Session,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventSessionUpdated {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventSessionUpdatedType,
    pub properties: EventSessionUpdatedProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventSessionDeletedType {
    #[serde(rename = "session.deleted")]
    SessionDeleted,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventSessionDeletedProperties {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub info: crate::responses::session::Session,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventSessionDeleted {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventSessionDeletedType,
    pub properties: EventSessionDeletedProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventSessionErrorType {
    #[serde(rename = "session.error")]
    SessionError,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::exclusive_union)]
#[serde(untagged)]
pub enum EventSessionErrorPropertiesError {
    ProviderAuthError(crate::events::session::ProviderAuthError),
    UnknownError(crate::events::session::UnknownError),
    MessageOutputLengthError(crate::events::session::MessageOutputLengthError),
    MessageAbortedError(crate::events::session::MessageAbortedError),
    StructuredOutputError(crate::events::session::StructuredOutputError),
    ContextOverflowError(crate::events::session::ContextOverflowError),
    ApiError(crate::events::session::ApiError),
    McpError(crate::events::session::McpError),
    PluginError(crate::events::session::PluginError),
    CompactError(crate::events::session::CompactError),
    WorkflowAbortError(crate::events::session::WorkflowAbortError),
    ConnectionError(crate::events::session::ConnectionError),
    SessionRequestError(crate::events::session::SessionRequestError),
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum EventSessionErrorPropertiesResult {
    #[serde(rename = "error")]
    Error,
    #[serde(rename = "aborted")]
    Aborted,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::empty_required)]
#[serde(deny_unknown_fields)]
pub struct EventSessionErrorProperties {
    #[schemars(required)]
    #[serde(
        rename = "sessionID",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub session_id: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub error: Option<EventSessionErrorPropertiesError>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub result: Option<EventSessionErrorPropertiesResult>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub retry: Option<bool>,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub attempt: Option<f64>,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        rename = "maxRetries",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub max_retries: Option<f64>,
    #[schemars(required)]
    #[serde(
        rename = "final",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub field_final: Option<bool>,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        rename = "retryDelayMs",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub retry_delay_ms: Option<f64>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventSessionError {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventSessionErrorType,
    pub properties: EventSessionErrorProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventSessionStatusType {
    #[serde(rename = "session.status")]
    SessionStatus,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventSessionStatusPropertiesStashStatus {
    #[serde(rename = "hasStash")]
    pub has_stash: bool,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventSessionStatusProperties {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub status: crate::events::session::SessionStatus,
    #[schemars(required)]
    #[serde(
        rename = "permissionMode",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub permission_mode: Option<String>,
    #[schemars(required)]
    #[serde(
        rename = "stashStatus",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub stash_status: Option<EventSessionStatusPropertiesStashStatus>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventSessionStatus {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventSessionStatusType,
    pub properties: EventSessionStatusProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventSessionIdleType {
    #[serde(rename = "session.idle")]
    SessionIdle,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventSessionIdleProperties {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        rename = "runningSubagents",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub running_subagents: Option<f64>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventSessionIdle {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventSessionIdleType,
    pub properties: EventSessionIdleProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventSessionCompactedType {
    #[serde(rename = "session.compacted")]
    SessionCompacted,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventSessionCompactedProperties {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub trigger: Option<String>,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        rename = "preCompactTokenCount",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub pre_compact_token_count: Option<f64>,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        rename = "postCompactTokenCount",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub post_compact_token_count: Option<f64>,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        rename = "compressionCount",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub compression_count: Option<f64>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventSessionCompacted {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventSessionCompactedType,
    pub properties: EventSessionCompactedProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventSessionStateChangedType {
    #[serde(rename = "session.state_changed")]
    SessionStateChanged,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::implicit_type)]
pub enum EventSessionStateChangedPropertiesState {
    #[serde(rename = "idle")]
    Idle,
    #[serde(rename = "running")]
    Running,
    #[serde(rename = "requires_action")]
    RequiresAction,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventSessionStateChangedProperties {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub state: EventSessionStateChangedPropertiesState,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventSessionStateChanged {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventSessionStateChangedType,
    pub properties: EventSessionStateChangedProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventSessionHookOutputType {
    #[serde(rename = "session.hook_output")]
    SessionHookOutput,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventSessionHookOutputProperties {
    #[schemars(required)]
    #[serde(
        rename = "sessionID",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub session_id: Option<String>,
    pub source: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub output: Option<String>,
    pub succeeded: bool,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub command: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub blocked: Option<bool>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventSessionHookOutput {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventSessionHookOutputType,
    pub properties: EventSessionHookOutputProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventSessionHookExecutionType {
    #[serde(rename = "session.hook_execution")]
    SessionHookExecution,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventSessionHookExecutionProperties {
    #[schemars(required)]
    #[serde(
        rename = "sessionID",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub session_id: Option<String>,
    #[serde(rename = "hookId")]
    pub hook_id: String,
    #[serde(rename = "hookName")]
    pub hook_name: String,
    #[serde(rename = "hookEvent")]
    pub hook_event: String,
    #[serde(rename = "eventType")]
    pub event_type: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub output: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub stdout: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub stderr: Option<String>,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        rename = "exitCode",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub exit_code: Option<f64>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub outcome: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventSessionHookExecution {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventSessionHookExecutionType,
    pub properties: EventSessionHookExecutionProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventSessionCompletedType {
    #[serde(rename = "session.completed")]
    SessionCompleted,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventSessionCompletedPropertiesReasonVariant1 {
    #[serde(rename = "completed")]
    Completed,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventSessionCompletedPropertiesReasonVariant2 {
    #[serde(rename = "failed")]
    Failed,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventSessionCompletedPropertiesReasonVariant3 {
    #[serde(rename = "aborted")]
    Aborted,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::exclusive_union)]
#[serde(untagged)]
pub enum EventSessionCompletedPropertiesReason {
    Variant1(EventSessionCompletedPropertiesReasonVariant1),
    Variant2(EventSessionCompletedPropertiesReasonVariant2),
    Variant3(EventSessionCompletedPropertiesReasonVariant3),
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventSessionCompletedProperties {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "promptID")]
    pub prompt_id: String,
    pub reason: EventSessionCompletedPropertiesReason,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub error: Option<::std::collections::BTreeMap<String, ::serde_json::Value>>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventSessionCompleted {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventSessionCompletedType,
    pub properties: EventSessionCompletedProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventSessionRevertedType {
    #[serde(rename = "session.reverted")]
    SessionReverted,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventSessionRevertedProperties {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[schemars(required)]
    #[serde(
        rename = "messageID",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub message_id: Option<String>,
    #[schemars(required)]
    #[serde(
        rename = "partID",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub part_id: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub snapshot: Option<::std::collections::BTreeMap<String, ::serde_json::Value>>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventSessionReverted {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventSessionRevertedType,
    pub properties: EventSessionRevertedProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventSessionAbortedSilentType {
    #[serde(rename = "session.aborted_silent")]
    SessionAbortedSilent,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventSessionAbortedSilentProperties {
    #[serde(rename = "sessionID")]
    pub session_id: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventSessionAbortedSilent {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventSessionAbortedSilentType,
    pub properties: EventSessionAbortedSilentProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventQueuedCommandConsumedType {
    #[serde(rename = "session.queued_command_consumed")]
    SessionQueuedCommandConsumed,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventQueuedCommandConsumedProperties {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "commandUuids")]
    pub command_uuids: Vec<String>,
    pub texts: Vec<String>,
    #[serde(rename = "queuedAts")]
    #[schemars(transform = crate::openapi_support::unformatted_items)]
    pub queued_ats: Vec<f64>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventQueuedCommandConsumed {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventQueuedCommandConsumedType,
    pub properties: EventQueuedCommandConsumedProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventQueuedCommandSnapshotType {
    #[serde(rename = "session.queued_command_snapshot")]
    SessionQueuedCommandSnapshot,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventQueuedCommandSnapshotPropertiesQueueItem {
    #[serde(rename = "commandUuid")]
    pub command_uuid: String,
    pub text: String,
    #[serde(rename = "inputType")]
    pub input_type: String,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "queuedAt")]
    pub queued_at: f64,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventQueuedCommandSnapshotProperties {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub queue: Vec<EventQueuedCommandSnapshotPropertiesQueueItem>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventQueuedCommandSnapshot {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventQueuedCommandSnapshotType,
    pub properties: EventQueuedCommandSnapshotProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventSessionNextCompactionStartedType {
    #[serde(rename = "session.next.compaction.started")]
    SessionNextCompactionStarted,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::implicit_type)]
pub enum EventSessionNextCompactionStartedPropertiesReason {
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "manual")]
    Manual,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventSessionNextCompactionStartedProperties {
    #[schemars(transform = crate::openapi_support::without_number_format)]
    pub timestamp: f64,
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "messageID")]
    pub message_id: String,
    pub reason: EventSessionNextCompactionStartedPropertiesReason,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventSessionNextCompactionStarted {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventSessionNextCompactionStartedType,
    pub properties: EventSessionNextCompactionStartedProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventSessionNextCompactionDeltaType {
    #[serde(rename = "session.next.compaction.delta")]
    SessionNextCompactionDelta,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventSessionNextCompactionDeltaProperties {
    #[schemars(transform = crate::openapi_support::without_number_format)]
    pub timestamp: f64,
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "messageID")]
    pub message_id: String,
    pub text: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventSessionNextCompactionDelta {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventSessionNextCompactionDeltaType,
    pub properties: EventSessionNextCompactionDeltaProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventSessionNextCompactionEndedType {
    #[serde(rename = "session.next.compaction.ended")]
    SessionNextCompactionEnded,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::implicit_type)]
pub enum EventSessionNextCompactionEndedPropertiesReason {
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "manual")]
    Manual,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventSessionNextCompactionEndedProperties {
    #[schemars(transform = crate::openapi_support::without_number_format)]
    pub timestamp: f64,
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "messageID")]
    pub message_id: String,
    pub reason: EventSessionNextCompactionEndedPropertiesReason,
    pub text: String,
    pub recent: String,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        rename = "preTokens",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub pre_tokens: Option<f64>,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        rename = "postTokens",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub post_tokens: Option<f64>,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        rename = "compressionCount",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub compression_count: Option<f64>,
    #[schemars(required)]
    #[serde(
        rename = "summaryText",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub summary_text: Option<String>,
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
pub struct EventSessionNextCompactionEnded {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventSessionNextCompactionEndedType,
    pub properties: EventSessionNextCompactionEndedProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventSessionNextToolInputStartedType {
    #[serde(rename = "session.next.tool.input.started")]
    SessionNextToolInputStarted,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventSessionNextToolInputStartedProperties {
    #[schemars(transform = crate::openapi_support::without_number_format)]
    pub timestamp: f64,
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "messageID")]
    pub message_id: String,
    #[serde(rename = "toolName")]
    pub tool_name: String,
    #[serde(rename = "callID")]
    pub call_id: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventSessionNextToolInputStarted {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventSessionNextToolInputStartedType,
    pub properties: EventSessionNextToolInputStartedProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventSessionNextToolInputDeltaType {
    #[serde(rename = "session.next.tool.input.delta")]
    SessionNextToolInputDelta,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventSessionNextToolInputDeltaProperties {
    #[schemars(transform = crate::openapi_support::without_number_format)]
    pub timestamp: f64,
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "messageID")]
    pub message_id: String,
    #[serde(rename = "callID")]
    pub call_id: String,
    pub input: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventSessionNextToolInputDelta {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventSessionNextToolInputDeltaType,
    pub properties: EventSessionNextToolInputDeltaProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventSessionNextToolInputEndedType {
    #[serde(rename = "session.next.tool.input.ended")]
    SessionNextToolInputEnded,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventSessionNextToolInputEndedProperties {
    #[schemars(transform = crate::openapi_support::without_number_format)]
    pub timestamp: f64,
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "messageID")]
    pub message_id: String,
    #[serde(rename = "callID")]
    pub call_id: String,
    pub input: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventSessionNextToolInputEnded {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventSessionNextToolInputEndedType,
    pub properties: EventSessionNextToolInputEndedProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventSessionNextToolProgressType {
    #[serde(rename = "session.next.tool.progress")]
    SessionNextToolProgress,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventSessionNextToolProgressProperties {
    #[schemars(transform = crate::openapi_support::without_number_format)]
    pub timestamp: f64,
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "messageID")]
    pub message_id: String,
    #[serde(rename = "callID")]
    pub call_id: String,
    pub output: String,
    #[serde(rename = "fullOutput")]
    pub full_output: String,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "elapsedTime")]
    pub elapsed_time: f64,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "lineCount")]
    pub line_count: f64,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "byteCount")]
    pub byte_count: f64,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventSessionNextToolProgress {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventSessionNextToolProgressType,
    pub properties: EventSessionNextToolProgressProperties,
}
