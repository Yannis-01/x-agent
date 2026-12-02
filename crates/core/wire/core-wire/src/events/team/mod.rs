#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventTeamMemberModeChangedType {
    #[serde(rename = "team.member.mode.changed")]
    TeamMemberModeChanged,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventTeamMemberModeChangedProperties {
    #[schemars(required)]
    #[serde(
        rename = "sessionID",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub session_id: Option<String>,
    pub team_name: String,
    pub member_name: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub member_agent_id: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub previous_mode: Option<String>,
    pub current_mode: String,
    pub changed_by: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventTeamMemberModeChanged {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventTeamMemberModeChangedType,
    pub properties: EventTeamMemberModeChangedProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventTeamSandboxPermissionRequestType {
    #[serde(rename = "team.sandbox.permission.request")]
    TeamSandboxPermissionRequest,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventTeamSandboxPermissionRequestProperties {
    pub request_id: String,
    pub worker_id: String,
    pub worker_name: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub worker_color: Option<String>,
    pub host: String,
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    pub created_at: f64,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventTeamSandboxPermissionRequest {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventTeamSandboxPermissionRequestType,
    pub properties: EventTeamSandboxPermissionRequestProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventTeamSandboxPermissionResponseType {
    #[serde(rename = "team.sandbox.permission.response")]
    TeamSandboxPermissionResponse,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventTeamSandboxPermissionResponseProperties {
    pub request_id: String,
    pub host: String,
    pub allow: bool,
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub timestamp: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventTeamSandboxPermissionResponse {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventTeamSandboxPermissionResponseType,
    pub properties: EventTeamSandboxPermissionResponseProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventTeamPermissionRequestType {
    #[serde(rename = "team.permission_request")]
    TeamPermissionRequest,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventTeamPermissionRequestProperties {
    pub team_name: String,
    pub agent_id: String,
    pub request_id: String,
    pub tool_name: String,
    pub tool_use_id: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub worker_name: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub worker_color: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub description: Option<String>,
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
#[serde(deny_unknown_fields)]
pub struct EventTeamPermissionRequest {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventTeamPermissionRequestType,
    pub properties: EventTeamPermissionRequestProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventTeamPermissionResponseType {
    #[serde(rename = "team.permission_response")]
    TeamPermissionResponse,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventTeamPermissionResponseProperties {
    pub team_name: String,
    pub agent_id: String,
    pub request_id: String,
    pub decision: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventTeamPermissionResponse {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventTeamPermissionResponseType,
    pub properties: EventTeamPermissionResponseProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventTeamPlanApprovalRequestType {
    #[serde(rename = "team.plan_approval_request")]
    TeamPlanApprovalRequest,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventTeamPlanApprovalRequestProperties {
    pub team_name: String,
    pub from: String,
    pub request_id: String,
    pub plan_content: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventTeamPlanApprovalRequest {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventTeamPlanApprovalRequestType,
    pub properties: EventTeamPlanApprovalRequestProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventTeamPlanApprovalResponseType {
    #[serde(rename = "team.plan_approval_response")]
    TeamPlanApprovalResponse,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventTeamPlanApprovalResponseProperties {
    pub team_name: String,
    pub from: String,
    pub request_id: String,
    pub approved: bool,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventTeamPlanApprovalResponse {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventTeamPlanApprovalResponseType,
    pub properties: EventTeamPlanApprovalResponseProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventTeamMemberStatusChangedType {
    #[serde(rename = "team.member.status.changed")]
    TeamMemberStatusChanged,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::implicit_type)]
pub enum EventTeamMemberStatusChangedPropertiesMemberStatus {
    #[serde(rename = "running")]
    Running,
    #[serde(rename = "idle")]
    Idle,
    #[serde(rename = "shutdown_requested")]
    ShutdownRequested,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventTeamMemberStatusChangedProperties {
    #[schemars(required)]
    #[serde(
        rename = "sessionID",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub session_id: Option<String>,
    pub team_name: String,
    pub member_name: String,
    pub member_status: EventTeamMemberStatusChangedPropertiesMemberStatus,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub member_agent_id: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventTeamMemberStatusChanged {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventTeamMemberStatusChangedType,
    pub properties: EventTeamMemberStatusChangedProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventTeamMemberTerminatedType {
    #[serde(rename = "team.member.terminated")]
    TeamMemberTerminated,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventTeamMemberTerminatedProperties {
    #[schemars(required)]
    #[serde(
        rename = "sessionID",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub session_id: Option<String>,
    pub team_name: String,
    pub member_name: String,
    pub reason: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventTeamMemberTerminated {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventTeamMemberTerminatedType,
    pub properties: EventTeamMemberTerminatedProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventTeamDeletedType {
    #[serde(rename = "team.deleted")]
    TeamDeleted,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::empty_required)]
#[serde(deny_unknown_fields)]
pub struct EventTeamDeletedProperties {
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
    pub team_name: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventTeamDeleted {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventTeamDeletedType,
    pub properties: EventTeamDeletedProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventTeamInboxMessageType {
    #[serde(rename = "team.inbox.message")]
    TeamInboxMessage,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventTeamInboxMessageProperties {
    pub team_name: String,
    pub recipient_name: String,
    pub sender_name: String,
    pub message_text: String,
    pub timestamp: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventTeamInboxMessage {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventTeamInboxMessageType,
    pub properties: EventTeamInboxMessageProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventTeamPermissionUpdateType {
    #[serde(rename = "team.permission_update")]
    TeamPermissionUpdate,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventTeamPermissionUpdateProperties {
    pub team_name: String,
    pub tool_name: String,
    pub rules: ::std::collections::BTreeMap<String, ::serde_json::Value>,
    pub behavior: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventTeamPermissionUpdate {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventTeamPermissionUpdateType,
    pub properties: EventTeamPermissionUpdateProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventTeamModeSetRequestType {
    #[serde(rename = "team.mode_set_request")]
    TeamModeSetRequest,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventTeamModeSetRequestProperties {
    pub team_name: String,
    pub mode: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventTeamModeSetRequest {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventTeamModeSetRequestType,
    pub properties: EventTeamModeSetRequestProperties,
}
