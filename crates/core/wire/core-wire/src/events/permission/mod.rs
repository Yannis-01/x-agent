#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventPermissionAskedType {
    #[serde(rename = "permission.asked")]
    PermissionAsked,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventPermissionAskedPropertiesTool {
    #[serde(rename = "messageID")]
    pub message_id: String,
    #[serde(rename = "callID")]
    pub call_id: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventPermissionAskedProperties {
    pub id: String,
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub permission: String,
    pub patterns: Vec<String>,
    pub metadata: ::std::collections::BTreeMap<String, ::serde_json::Value>,
    pub always: Vec<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub tool: Option<EventPermissionAskedPropertiesTool>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventPermissionAsked {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventPermissionAskedType,
    pub properties: EventPermissionAskedProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventPermissionRepliedType {
    #[serde(rename = "permission.replied")]
    PermissionReplied,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::implicit_type)]
pub enum EventPermissionRepliedPropertiesReply {
    #[serde(rename = "once")]
    Once,
    #[serde(rename = "always")]
    Always,
    #[serde(rename = "reject")]
    Reject,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::implicit_type)]
pub enum EventPermissionRepliedPropertiesEffectiveReply {
    #[serde(rename = "once")]
    Once,
    #[serde(rename = "always")]
    Always,
    #[serde(rename = "reject")]
    Reject,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventPermissionRepliedProperties {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "requestID")]
    pub request_id: String,
    pub reply: EventPermissionRepliedPropertiesReply,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub effective_reply: Option<EventPermissionRepliedPropertiesEffectiveReply>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventPermissionReplied {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventPermissionRepliedType,
    pub properties: EventPermissionRepliedProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventPermissionModeChangedType {
    #[serde(rename = "permission.mode_changed")]
    PermissionModeChanged,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventPermissionModeChangedProperties {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub mode: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub available: Option<bool>,
    #[schemars(required)]
    #[serde(
        rename = "unavailableReason",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub unavailable_reason: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventPermissionModeChanged {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventPermissionModeChangedType,
    pub properties: EventPermissionModeChangedProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventPermissionRulesUpdatedType {
    #[serde(rename = "permission.rules_updated")]
    PermissionRulesUpdated,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventPermissionRulesUpdatedProperties {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "allowRules")]
    pub allow_rules: ::std::collections::BTreeMap<String, ::serde_json::Value>,
    #[serde(rename = "denyRules")]
    pub deny_rules: ::std::collections::BTreeMap<String, ::serde_json::Value>,
    #[schemars(required)]
    #[serde(
        rename = "askRules",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub ask_rules: Option<::std::collections::BTreeMap<String, ::serde_json::Value>>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventPermissionRulesUpdated {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventPermissionRulesUpdatedType,
    pub properties: EventPermissionRulesUpdatedProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventPermissionTimeoutType {
    #[serde(rename = "permission.timeout")]
    PermissionTimeout,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventPermissionTimeoutProperties {
    #[serde(rename = "requestId")]
    pub request_id: String,
    pub reason: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventPermissionTimeout {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventPermissionTimeoutType,
    pub properties: EventPermissionTimeoutProperties,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const, transform = crate::openapi_support::implicit_type)]
pub enum EventPermissionRequestedType {
    #[serde(rename = "permission.requested")]
    PermissionRequested,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct EventPermissionRequestedProperties {
    #[serde(rename = "toolName")]
    pub tool_name: String,
    pub input: ::std::collections::BTreeMap<String, ::serde_json::Value>,
    #[serde(rename = "requestId")]
    pub request_id: String,
    #[schemars(transform = crate::openapi_support::exclusive_union, with = "crate::openapi_support::NullableUnion<String>")]
    #[serde(deserialize_with = "crate::openapi_support::nullable")]
    pub message: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[serde(deny_unknown_fields)]
pub struct EventPermissionRequested {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: EventPermissionRequestedType,
    pub properties: EventPermissionRequestedProperties,
}
