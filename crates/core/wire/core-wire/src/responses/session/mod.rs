mod native;
pub use native::*;

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
pub enum SessionChangedFileStatus {
    #[serde(rename = "added")]
    Added,
    #[serde(rename = "modified")]
    Modified,
    #[serde(rename = "deleted")]
    Deleted,
    #[serde(rename = "renamed")]
    Renamed,
    #[serde(rename = "untracked")]
    Untracked,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum SessionCommandResponseInfoRole {
    #[serde(rename = "assistant")]
    Assistant,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct SessionCommandResponseInfoTime {
    #[schemars(transform = crate::openapi_support::without_number_format)]
    pub created: f64,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub completed: Option<f64>,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct SessionCommandResponseInfoError {
    pub message: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub code: Option<String>,
    #[schemars(required, transform = crate::openapi_support::object_schema)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub details: Option<::serde_json::Value>,
    #[serde(
        flatten,
        serialize_with = "SessionCommandResponseInfoError::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl SessionCommandResponseInfoError {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["message", "code", "details"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for SessionCommandResponseInfoError {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("SessionCommandResponseInfoError")
            .field("message", &self.message)
            .field("code", &self.code)
            .field("details", &self.details)
            .finish_non_exhaustive()
    }
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct SessionCommandResponseInfoPath {
    pub cwd: String,
    pub root: String,
    #[serde(
        flatten,
        serialize_with = "SessionCommandResponseInfoPath::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl SessionCommandResponseInfoPath {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["cwd", "root"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for SessionCommandResponseInfoPath {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("SessionCommandResponseInfoPath")
            .field("cwd", &self.cwd)
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum SessionCommandResponseInfoFinish {
    #[serde(rename = "completed")]
    Completed,
    #[serde(rename = "tool-calls-pending")]
    ToolCallsPending,
    #[serde(rename = "unknown")]
    Unknown,
    #[serde(rename = "failed")]
    Failed,
    #[serde(rename = "error")]
    Error,
    #[serde(rename = "tool-calls-finish")]
    ToolCallsFinish,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct SessionCommandResponseInfo {
    pub id: String,
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub role: SessionCommandResponseInfoRole,
    pub time: SessionCommandResponseInfoTime,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub error: Option<SessionCommandResponseInfoError>,
    #[schemars(required)]
    #[serde(
        rename = "parentID",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub parent_id: Option<String>,
    #[schemars(required)]
    #[serde(
        rename = "modelID",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub model_id: Option<String>,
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
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub mode: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub agent: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub path: Option<SessionCommandResponseInfoPath>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub summary: Option<String>,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub cost: Option<f64>,
    #[schemars(required, extend("propertyNames" = {"type":"string"}), transform = crate::openapi_support::open_properties)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub tokens: Option<::std::collections::BTreeMap<String, ::serde_json::Value>>,
    #[schemars(required, transform = crate::openapi_support::object_schema)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub structured: Option<::serde_json::Value>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub variant: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub finish: Option<SessionCommandResponseInfoFinish>,
    #[schemars(required)]
    #[serde(
        rename = "backgroundQuery",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub background_query: Option<bool>,
    #[serde(
        flatten,
        serialize_with = "SessionCommandResponseInfo::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl SessionCommandResponseInfo {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &[
                "id",
                "sessionID",
                "role",
                "time",
                "error",
                "parentID",
                "modelID",
                "providerID",
                "mode",
                "agent",
                "path",
                "summary",
                "cost",
                "tokens",
                "structured",
                "variant",
                "finish",
                "backgroundQuery",
            ],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for SessionCommandResponseInfo {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("SessionCommandResponseInfo")
            .field("id", &self.id)
            .field("session_id", &self.session_id)
            .field("role", &self.role)
            .field("time", &self.time)
            .field("error", &self.error)
            .field("parent_id", &self.parent_id)
            .field("model_id", &self.model_id)
            .field("provider_id", &self.provider_id)
            .field("mode", &self.mode)
            .field("agent", &self.agent)
            .field("path", &self.path)
            .field("summary", &self.summary)
            .field("cost", &self.cost)
            .field("tokens", &self.tokens)
            .field("structured", &self.structured)
            .field("variant", &self.variant)
            .field("finish", &self.finish)
            .field("background_query", &self.background_query)
            .finish_non_exhaustive()
    }
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::open_properties)]
pub struct SessionCommandResponsePartsItem {
    pub id: String,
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
        rename = "messageID",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub message_id: Option<String>,
    #[serde(rename = "type")]
    pub field_type: String,
    #[serde(
        flatten,
        serialize_with = "SessionCommandResponsePartsItem::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl SessionCommandResponsePartsItem {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["id", "sessionID", "messageID", "type"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for SessionCommandResponsePartsItem {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("SessionCommandResponsePartsItem")
            .field("id", &self.id)
            .field("session_id", &self.session_id)
            .field("message_id", &self.message_id)
            .field("field_type", &self.field_type)
            .finish_non_exhaustive()
    }
}

#[doc = "SessionCommandResponseSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct SessionCommandResponse {
    pub info: SessionCommandResponseInfo,
    pub parts: Vec<SessionCommandResponsePartsItem>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum PermissionRuleAction {
    #[serde(rename = "allow")]
    Allow,
    #[serde(rename = "deny")]
    Deny,
    #[serde(rename = "ask")]
    Ask,
}

#[doc = "PermissionRuleSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct PermissionRule {
    pub permission: String,
    pub pattern: String,
    pub action: PermissionRuleAction,
}

#[doc = "PermissionRulesetSchema"]
pub type PermissionRuleset = Vec<crate::responses::session::PermissionRule>;

#[doc = "PermissionRulesetSchema"]
#[derive(schemars::JsonSchema)]
#[schemars(rename = "PermissionRuleset", extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
pub struct PermissionRulesetSchema(pub PermissionRuleset);

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum SessionStatusMapValueValueIdleType {
    #[serde(rename = "idle")]
    Idle,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct SessionStatusMapValueValueIdle {
    #[serde(rename = "type")]
    pub field_type: SessionStatusMapValueValueIdleType,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum SessionStatusMapValueValueBusyType {
    #[serde(rename = "busy")]
    Busy,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct SessionStatusMapValueValueBusy {
    #[serde(rename = "type")]
    pub field_type: SessionStatusMapValueValueBusyType,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum SessionStatusMapValueValueRequiresActionType {
    #[serde(rename = "requires_action")]
    RequiresAction,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct SessionStatusMapValueValueRequiresActionDetails {
    pub tool_name: String,
    pub action_description: String,
    pub tool_use_id: String,
    pub request_id: String,
    #[schemars(required, extend("propertyNames" = {"type":"string"}), transform = crate::openapi_support::open_properties)]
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
pub struct SessionStatusMapValueValueRequiresAction {
    #[serde(rename = "type")]
    pub field_type: SessionStatusMapValueValueRequiresActionType,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub details: Option<SessionStatusMapValueValueRequiresActionDetails>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(untagged)]
pub enum SessionStatusMapValueValue {
    Idle(SessionStatusMapValueValueIdle),
    Busy(SessionStatusMapValueValueBusy),
    RequiresAction(SessionStatusMapValueValueRequiresAction),
}

#[doc = "SessionStatusMapSchema"]
pub type SessionStatusMap = ::std::collections::BTreeMap<String, SessionStatusMapValueValue>;

#[doc = "SessionStatusMapSchema"]
#[derive(schemars::JsonSchema)]
#[schemars(rename = "SessionStatusMap", extend("$schema" = "https://json-schema.org/draft/2020-12/schema", "propertyNames" = {"type":"string"}))]
pub struct SessionStatusMapSchema(pub SessionStatusMap);

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct SessionSummaryDiffsItem {
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub path: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub file: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub patch: Option<String>,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub additions: Option<f64>,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub deletions: Option<f64>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub status: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct SessionSummary {
    #[schemars(transform = crate::openapi_support::without_number_format)]
    pub additions: f64,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    pub deletions: f64,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    pub files: f64,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub diffs: Option<Vec<SessionSummaryDiffsItem>>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct SessionTokensCache {
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub read: Option<f64>,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub write: Option<f64>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct SessionTokens {
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub input: Option<f64>,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub output: Option<f64>,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub reasoning: Option<f64>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub cache: Option<SessionTokensCache>,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        rename = "contextWindow",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub context_window: Option<f64>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct SessionModel {
    #[serde(rename = "providerID")]
    pub provider_id: String,
    pub id: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub variant: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct SessionTime {
    #[schemars(transform = crate::openapi_support::without_number_format)]
    pub created: f64,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub updated: Option<f64>,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub compacting: Option<f64>,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub archived: Option<f64>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct SessionRevert {
    #[serde(rename = "messageID")]
    pub message_id: String,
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
    pub operation: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub snapshot: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub diff: Option<String>,
    #[schemars(required)]
    #[serde(
        rename = "removedMessageIds",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub removed_message_ids: Option<Vec<String>>,
    #[schemars(required)]
    #[serde(
        rename = "summaryMessageIds",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub summary_message_ids: Option<Vec<String>>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum SessionStatus {
    #[serde(rename = "busy")]
    Busy,
    #[serde(rename = "idle")]
    Idle,
    #[serde(rename = "requires_action")]
    RequiresAction,
}

#[doc = "SessionResponseSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct Session {
    pub id: String,
    pub slug: String,
    #[serde(rename = "projectID")]
    pub project_id: String,
    #[schemars(required)]
    #[serde(
        rename = "workspaceID",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub workspace_id: Option<String>,
    pub directory: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub path: Option<String>,
    #[schemars(required)]
    #[serde(
        rename = "parentID",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub parent_id: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub summary: Option<SessionSummary>,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub cost: Option<f64>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub tokens: Option<SessionTokens>,
    #[schemars(required, extend("propertyNames" = {"type":"string"}), transform = crate::openapi_support::open_properties)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub share: Option<::std::collections::BTreeMap<String, ::serde_json::Value>>,
    pub title: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub agent: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub model: Option<SessionModel>,
    pub version: String,
    #[schemars(required, extend("propertyNames" = {"type":"string"}), transform = crate::openapi_support::open_properties)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub metadata: Option<::std::collections::BTreeMap<String, ::serde_json::Value>>,
    pub time: SessionTime,
    #[schemars(with = "crate::responses::session::PermissionRulesetSchema")]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub permission: Option<crate::responses::session::PermissionRuleset>,
    #[schemars(with = "crate::requests::prompt::PermissionModeInput")]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub permission_mode: Option<crate::requests::prompt::PermissionModeInput>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub revert: Option<SessionRevert>,
    #[schemars(required)]
    #[serde(
        rename = "firstPrompt",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub first_prompt: Option<String>,
    #[schemars(with = "crate::openapi_support::Nullable<String>")]
    #[serde(
        rename = "customTitle",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub custom_title: Option<Option<String>>,
    #[schemars(with = "crate::openapi_support::Nullable<String>")]
    #[serde(
        rename = "gitBranch",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub git_branch: Option<Option<String>>,
    #[schemars(with = "crate::openapi_support::Nullable<String>")]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub tag: Option<Option<String>>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub status: Option<SessionStatus>,
    #[schemars(with = "crate::openapi_support::Nullable<String>")]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub active_prompt_id: Option<Option<String>>,
    #[schemars(with = "crate::openapi_support::Nullable<String>")]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub active_message_id: Option<Option<String>>,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        rename = "fileSize",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub file_size: Option<f64>,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        rename = "messageCount",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub message_count: Option<f64>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(untagged)]
#[allow(
    clippy::large_enum_variant,
    reason = "Preserve the public by-value message variants"
)]
pub enum MessageWithPartsInfo {
    UserMessage(crate::events::message::UserMessage),
    AssistantMessage(crate::events::message::AssistantMessage),
}

#[doc = "MessageResponseSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct MessageWithParts {
    pub info: MessageWithPartsInfo,
    pub parts: Vec<crate::events::message::Part>,
}

#[doc = "SessionDiffFileSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct SnapshotFileDiff {
    pub file: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub patch: Option<String>,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub additions: Option<f64>,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub deletions: Option<f64>,
    pub status: crate::responses::session::SessionChangedFileStatus,
    pub path: String,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        rename = "linesAdded",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub lines_added: Option<f64>,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        rename = "linesRemoved",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub lines_removed: Option<f64>,
    #[schemars(required)]
    #[serde(
        rename = "isNewFile",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub is_new_file: Option<bool>,
    #[schemars(required)]
    #[serde(
        rename = "isUntracked",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub is_untracked: Option<bool>,
    #[schemars(required)]
    #[serde(
        rename = "isBinary",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub is_binary: Option<bool>,
    #[schemars(required)]
    #[serde(
        rename = "isLargeFile",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub is_large_file: Option<bool>,
    #[schemars(required)]
    #[serde(
        rename = "isTruncated",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub is_truncated: Option<bool>,
}

#[doc = "SessionDiffResponseSchema"]
pub type SnapshotFileDiffArray = Vec<crate::responses::session::SnapshotFileDiff>;

#[doc = "SessionDiffResponseSchema"]
#[derive(schemars::JsonSchema)]
#[schemars(rename = "SnapshotFileDiffArray", extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
pub struct SnapshotFileDiffArraySchema(pub SnapshotFileDiffArray);

#[doc = "SessionArraySchema"]
pub type SessionArray = Vec<crate::responses::session::Session>;

#[doc = "SessionArraySchema"]
#[derive(schemars::JsonSchema)]
#[schemars(rename = "SessionArray", extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
pub struct SessionArraySchema(pub SessionArray);

#[doc = "MessageCursorSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct MessageCursor {
    #[doc = "前一页游标 = 当前结果集首条 messageID。before 传入此值可查到非空数据；null 表示前面无更多数据。"]
    #[schemars(with = "crate::openapi_support::Nullable<String>")]
    #[serde(deserialize_with = "crate::openapi_support::nullable")]
    pub previous: Option<String>,
    #[doc = "后一页游标 = 当前结果集末条 messageID。after 传入此值可查到非空数据；null 表示后面无更多数据。"]
    #[schemars(with = "crate::openapi_support::Nullable<String>")]
    #[serde(deserialize_with = "crate::openapi_support::nullable")]
    pub next: Option<String>,
}

#[doc = "MessageArrayWithCursorResponseSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct MessageWithPartsArrayWithCursor {
    #[doc = "消息数组"]
    pub data: Vec<crate::responses::session::MessageWithParts>,
    #[doc = "分页游标"]
    pub cursor: crate::responses::session::MessageCursor,
}

#[doc = "SessionContextTokenBudgetSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct SessionContextTokenBudget {
    #[doc = "Estimated tokens currently used by session messages"]
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub used: Option<f64>,
    #[doc = "Max context window tokens for the session model"]
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub available: Option<f64>,
    #[doc = "Context usage percentage (used / available * 100, clamped 0-100)"]
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub percentage: Option<f64>,
}

#[doc = "SessionContextCompactSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct SessionContextCompact {
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub available: Option<bool>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub last_compacted_at: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub reason: Option<String>,
}

#[doc = "SessionContextAttachmentSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct SessionContextAttachment {
    #[serde(rename = "type")]
    pub field_type: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub path: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub uri: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct SessionContextResponseCategoriesItem {
    pub name: String,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    pub tokens: f64,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct SessionContextResponseMemoryFilesItem {
    #[serde(rename = "type")]
    pub field_type: String,
    pub path: String,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    pub tokens: f64,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct SessionContextResponseMcpToolsItem {
    pub name: String,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    pub tokens: f64,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct SessionContextResponseAgentsItem {
    #[serde(rename = "agentType")]
    pub agent_type: String,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    pub tokens: f64,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct SessionContextResponseSkills {
    #[schemars(transform = crate::openapi_support::without_number_format)]
    pub tokens: f64,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "skillCount")]
    pub skill_count: f64,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct SessionContextResponseMessageBreakdownToolCallsByTypeItem {
    pub name: String,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "callTokens")]
    pub call_tokens: f64,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "resultTokens")]
    pub result_tokens: f64,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct SessionContextResponseMessageBreakdownAttachmentsByTypeItem {
    pub name: String,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    pub tokens: f64,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct SessionContextResponseMessageBreakdown {
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "toolCallTokens")]
    pub tool_call_tokens: f64,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "toolResultTokens")]
    pub tool_result_tokens: f64,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "attachmentTokens")]
    pub attachment_tokens: f64,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "assistantMessageTokens")]
    pub assistant_message_tokens: f64,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "userMessageTokens")]
    pub user_message_tokens: f64,
    #[schemars(required)]
    #[serde(
        rename = "toolCallsByType",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub tool_calls_by_type: Option<Vec<SessionContextResponseMessageBreakdownToolCallsByTypeItem>>,
    #[schemars(required)]
    #[serde(
        rename = "attachmentsByType",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub attachments_by_type:
        Option<Vec<SessionContextResponseMessageBreakdownAttachmentsByTypeItem>>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct SessionContextResponseApiUsage {
    #[schemars(transform = crate::openapi_support::without_number_format)]
    pub input_tokens: f64,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    pub output_tokens: f64,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    pub cache_creation_input_tokens: f64,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    pub cache_read_input_tokens: f64,
}

#[doc = "SessionContextResponseSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct SessionContextResponse {
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub session_id: Option<String>,
    #[schemars(with = "crate::responses::session::SessionContextTokenBudget")]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub token_budget: Option<crate::responses::session::SessionContextTokenBudget>,
    #[schemars(with = "crate::responses::session::SessionContextCompact")]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub compact: Option<crate::responses::session::SessionContextCompact>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub attachments: Option<Vec<crate::responses::session::SessionContextAttachment>>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub summary: Option<String>,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        rename = "totalTokens",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub total_tokens: Option<f64>,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        rename = "maxTokens",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub max_tokens: Option<f64>,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        rename = "rawMaxTokens",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub raw_max_tokens: Option<f64>,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub percentage: Option<f64>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub model: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub categories: Option<Vec<SessionContextResponseCategoriesItem>>,
    #[schemars(required)]
    #[serde(
        rename = "memoryFiles",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub memory_files: Option<Vec<SessionContextResponseMemoryFilesItem>>,
    #[schemars(required)]
    #[serde(
        rename = "mcpTools",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub mcp_tools: Option<Vec<SessionContextResponseMcpToolsItem>>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub agents: Option<Vec<SessionContextResponseAgentsItem>>,
    #[schemars(with = "crate::openapi_support::NullableUnion<SessionContextResponseSkills>")]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub skills: Option<Option<SessionContextResponseSkills>>,
    #[schemars(with = "crate::openapi_support::Nullable<f64>", transform = crate::openapi_support::without_number_format)]
    #[serde(
        rename = "autoCompactThreshold",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub auto_compact_threshold: Option<Option<f64>>,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        rename = "autoCompactBuffer",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub auto_compact_buffer: Option<f64>,
    #[schemars(required)]
    #[serde(
        rename = "isAutoCompactEnabled",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub is_auto_compact_enabled: Option<bool>,
    #[schemars(
        with = "crate::openapi_support::NullableUnion<SessionContextResponseMessageBreakdown>"
    )]
    #[serde(
        rename = "messageBreakdown",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub message_breakdown: Option<Option<SessionContextResponseMessageBreakdown>>,
    #[schemars(with = "crate::openapi_support::NullableUnion<SessionContextResponseApiUsage>")]
    #[serde(
        rename = "apiUsage",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub api_usage: Option<Option<SessionContextResponseApiUsage>>,
}

#[doc = "SessionFileSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct SessionFile {
    #[doc = "Absolute path of the tracked file (readFileState cache key)"]
    #[serde(rename = "filePath")]
    pub file_path: String,
    #[doc = "File size in bytes (fs.stat), 0 when stat fails"]
    #[schemars(transform = crate::openapi_support::without_number_format, extend("minimum" = 0, "maximum" = 9007199254740991_i64))]
    pub size: i64,
    #[doc = "Last read time ISO 8601 from readFileState timestamp, null when absent"]
    #[schemars(with = "crate::openapi_support::Nullable<String>")]
    #[serde(
        rename = "lastReadAt",
        deserialize_with = "crate::openapi_support::nullable"
    )]
    pub last_read_at: Option<String>,
}

#[doc = "SessionFilesResponseSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct SessionFilesResponse {
    #[doc = "Tracked files in this session"]
    pub files: Vec<crate::responses::session::SessionFile>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum SessionSummarizeResponseResult {
    #[serde(rename = "ok")]
    Ok,
    #[serde(rename = "error")]
    Error,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum SessionSummarizeResponseTrigger {
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "manual")]
    Manual,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum SessionSummarizeResponseDirection {
    #[serde(rename = "up_to")]
    UpTo,
    #[serde(rename = "from")]
    From,
}

#[doc = "SessionSummarizeResponseSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct SessionSummarizeResponse {
    pub result: SessionSummarizeResponseResult,
    #[schemars(with = "crate::openapi_support::Nullable<String>")]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub reason: Option<Option<String>>,
    #[schemars(with = "crate::openapi_support::Nullable<String>")]
    #[serde(
        rename = "summaryText",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub summary_text: Option<Option<String>>,
    #[schemars(with = "crate::openapi_support::Nullable<f64>", transform = crate::openapi_support::without_number_format)]
    #[serde(
        rename = "preTokens",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub pre_tokens: Option<Option<f64>>,
    #[schemars(with = "crate::openapi_support::Nullable<f64>", transform = crate::openapi_support::without_number_format)]
    #[serde(
        rename = "postTokens",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub post_tokens: Option<Option<f64>>,
    #[schemars(with = "crate::openapi_support::Nullable<f64>", transform = crate::openapi_support::without_number_format)]
    #[serde(
        rename = "autoCompactThreshold",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub auto_compact_threshold: Option<Option<f64>>,
    #[schemars(with = "crate::openapi_support::NullableUnion<SessionSummarizeResponseTrigger>")]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub trigger: Option<Option<SessionSummarizeResponseTrigger>>,
    #[schemars(with = "crate::openapi_support::Nullable<f64>", transform = crate::openapi_support::without_number_format)]
    #[serde(
        rename = "messagesSummarized",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub messages_summarized: Option<Option<f64>>,
    #[schemars(with = "crate::openapi_support::Nullable<String>")]
    #[serde(
        rename = "userContext",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub user_context: Option<Option<String>>,
    #[schemars(with = "crate::openapi_support::NullableUnion<SessionSummarizeResponseDirection>")]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub direction: Option<Option<SessionSummarizeResponseDirection>>,
    #[schemars(with = "crate::openapi_support::Nullable<f64>", transform = crate::openapi_support::without_number_format)]
    #[serde(
        rename = "compressionCount",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub compression_count: Option<Option<f64>>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct TurnDiffArrayValueItemFilesItemHunksItem {
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "oldStart")]
    pub old_start: f64,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "oldLines")]
    pub old_lines: f64,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "newStart")]
    pub new_start: f64,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "newLines")]
    pub new_lines: f64,
    pub lines: Vec<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct TurnDiffArrayValueItemFilesItem {
    #[serde(rename = "filePath")]
    pub file_path: String,
    #[serde(rename = "isNewFile")]
    pub is_new_file: bool,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "linesAdded")]
    pub lines_added: f64,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "linesRemoved")]
    pub lines_removed: f64,
    pub hunks: Vec<TurnDiffArrayValueItemFilesItemHunksItem>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct TurnDiffArrayValueItemStats {
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "filesChanged")]
    pub files_changed: f64,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "linesAdded")]
    pub lines_added: f64,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "linesRemoved")]
    pub lines_removed: f64,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct TurnDiffArrayValueItem {
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "turnIndex")]
    pub turn_index: f64,
    #[schemars(required)]
    #[serde(
        rename = "messageID",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub message_id: Option<String>,
    #[serde(rename = "userPromptPreview")]
    pub user_prompt_preview: String,
    pub timestamp: String,
    pub files: Vec<TurnDiffArrayValueItemFilesItem>,
    pub stats: TurnDiffArrayValueItemStats,
}

#[doc = "TurnDiffArraySchema"]
pub type TurnDiffArray = Vec<TurnDiffArrayValueItem>;

#[doc = "TurnDiffArraySchema"]
#[derive(schemars::JsonSchema)]
#[schemars(rename = "TurnDiffArray", extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
pub struct TurnDiffArraySchema(pub TurnDiffArray);

#[doc = "GET /session (`session.list`). 200 application/json. 会话列表"]
pub type SessionListResponse200 = crate::responses::session::SessionArray;

#[doc = "POST /session (`session.create`). 200 application/json. 已创建的会话"]
pub type SessionCreateResponse200 = crate::responses::session::Session;

#[doc = "GET /session/status (`session.status`). 200 application/json. 会话状态映射"]
pub type SessionStatusResponse200 = crate::responses::session::SessionStatusMap;

#[doc = "GET /session/{sessionID} (`session.get`). 200 application/json. 会话详情"]
pub type SessionGetResponse200 = crate::responses::session::Session;

#[doc = "PATCH /session/{sessionID} (`session.update`). 200 application/json. 已更新的会话"]
pub type SessionUpdateResponse200 = crate::responses::session::Session;

#[doc = "DELETE /session/{sessionID} (`session.delete`). 200 application/json. Deleted session"]
pub type SessionDeleteResponse200 = crate::responses::instance::BooleanResponse;

#[doc = "GET /session/{sessionID}/files (`session.files`). 200 application/json. 会话已跟踪文件列表（路径 + 大小 + 读取时间）"]
pub type SessionFilesResponse200 = crate::responses::session::SessionFilesResponse;

#[doc = "GET /session/{sessionID}/children (`session.children`). 200 application/json. 子会话"]
pub type SessionChildrenResponse200 = crate::responses::session::SessionArray;

#[doc = "GET /session/{sessionID}/message (`session.messages`). 200 application/json. 会话消息（含分页游标）"]
pub type SessionMessagesResponse200 = crate::responses::session::MessageWithPartsArrayWithCursor;

#[doc = "POST /session/{sessionID}/command (`session.command`). 200 application/json. 带 parts 的助手消息类型"]
pub type SessionCommandResponse200 = crate::responses::session::SessionCommandResponse;

#[doc = "POST /session/{sessionID}/fork (`session.fork`). 200 application/json. 已分叉的会话"]
pub type SessionForkResponse200 = crate::responses::session::Session;

#[doc = "GET /session/{sessionID}/diff (`session.diff`). 200 application/json. 会话 diff"]
pub type SessionDiffResponse200 = crate::responses::session::SnapshotFileDiffArray;

#[doc = "GET /session/{sessionID}/context (`session.context`). 200 application/json. 会话上下文用量，包含最大 token 数、已用 token 数和使用百分比"]
pub type SessionContextResponse200 = crate::responses::session::SessionContextResponse;

#[doc = "POST /session/{sessionID}/revert (`session.revert`). 200 application/json. 已回退的会话"]
pub type SessionRevertResponse200 = crate::responses::session::Session;

#[doc = "POST /session/{sessionID}/summarize (`session.summarize`). 200 application/json. Summarized"]
pub type SessionSummarizeResponse200V1 = crate::responses::instance::BooleanResponse;

#[doc = "POST /session/{sessionID}/summarize (`session.summarize`). 200 application/json. Summarized"]
pub type SessionSummarizeResponse200V2 = crate::responses::session::SessionSummarizeResponse;

#[doc = "GET /session/{sessionID}/turn-diffs (`session.turnDiffs`). 200 application/json. Array of turn diffs grouped by user prompt turns"]
pub type SessionTurnDiffsResponse200 = crate::responses::session::TurnDiffArray;
