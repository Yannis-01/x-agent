mod native;
pub use native::*;

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum PermissionReplyRequestReply {
    #[serde(rename = "once")]
    Once,
    #[serde(rename = "always")]
    Always,
    #[serde(rename = "reject")]
    Reject,
}

#[doc = "PermissionReplyRequestSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct PermissionReplyRequest {
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub reply: Option<PermissionReplyRequestReply>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub message: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum PermissionRuleAddRequestSource {
    #[serde(rename = "userSettings")]
    UserSettings,
    #[serde(rename = "additionalSettings")]
    AdditionalSettings,
    #[serde(rename = "projectSettings")]
    ProjectSettings,
    #[serde(rename = "localSettings")]
    LocalSettings,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum PermissionRuleAddRequestRuleBehavior {
    #[serde(rename = "allow")]
    Allow,
    #[serde(rename = "deny")]
    Deny,
    #[serde(rename = "ask")]
    Ask,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct PermissionRuleAddRequestRuleValue {
    #[serde(rename = "toolName")]
    pub tool_name: String,
    #[schemars(required)]
    #[serde(
        rename = "ruleContent",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub rule_content: Option<String>,
    #[serde(
        flatten,
        serialize_with = "PermissionRuleAddRequestRuleValue::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl PermissionRuleAddRequestRuleValue {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["toolName", "ruleContent"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for PermissionRuleAddRequestRuleValue {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("PermissionRuleAddRequestRuleValue")
            .field("tool_name", &self.tool_name)
            .field("rule_content", &self.rule_content)
            .finish_non_exhaustive()
    }
}

#[doc = "PermissionRuleAddRequestSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct PermissionRuleAddRequest {
    pub source: PermissionRuleAddRequestSource,
    #[serde(rename = "ruleBehavior")]
    pub rule_behavior: PermissionRuleAddRequestRuleBehavior,
    #[serde(rename = "ruleValue")]
    pub rule_value: PermissionRuleAddRequestRuleValue,
    #[doc = "目标工作目录（操作非当前 cwd 的 projectSettings/localSettings）"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub directory: Option<String>,
    #[doc = "目标 workspace ID（与 directory 二选一，通过 workspaceId 反查 cwd）"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub workspace: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum PermissionRuleDeleteRequestSource {
    #[serde(rename = "userSettings")]
    UserSettings,
    #[serde(rename = "additionalSettings")]
    AdditionalSettings,
    #[serde(rename = "projectSettings")]
    ProjectSettings,
    #[serde(rename = "localSettings")]
    LocalSettings,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum PermissionRuleDeleteRequestRuleBehavior {
    #[serde(rename = "allow")]
    Allow,
    #[serde(rename = "deny")]
    Deny,
    #[serde(rename = "ask")]
    Ask,
}

#[doc = "PermissionRuleDeleteRequestSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct PermissionRuleDeleteRequest {
    pub source: PermissionRuleDeleteRequestSource,
    #[serde(rename = "ruleBehavior")]
    pub rule_behavior: PermissionRuleDeleteRequestRuleBehavior,
    #[serde(rename = "rawRuleString")]
    pub raw_rule_string: String,
    #[doc = "目标工作目录（操作非当前 cwd 的 projectSettings/localSettings）"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub directory: Option<String>,
    #[doc = "目标 workspace ID（与 directory 二选一，通过 workspaceId 反查 cwd）"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub workspace: Option<String>,
}

#[doc = "GET /permission (`permission.list`)."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct PermissionListQuery {
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub directory: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub workspace: Option<String>,
}

#[doc = "POST /permission/{requestID}/reply (`permission.reply`)."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct PermissionReplyPath {
    #[serde(rename = "requestID")]
    pub request_id: String,
}

#[doc = "POST /permission/{requestID}/reply (`permission.reply`)."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct PermissionReplyQuery {
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub directory: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub workspace: Option<String>,
}

#[doc = "POST /permission/{requestID}/reply (`permission.reply`)."]
pub type PermissionReplyBody = crate::requests::permission::PermissionReplyRequest;

#[doc = "按行为过滤"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum PermissionRulesListQueryBehavior {
    #[serde(rename = "allow")]
    Allow,
    #[serde(rename = "deny")]
    Deny,
    #[serde(rename = "ask")]
    Ask,
}

#[doc = "GET /permission/rules (`permission.rules.list`)."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct PermissionRulesListQuery {
    #[doc = "按行为过滤"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub behavior: Option<PermissionRulesListQueryBehavior>,
    #[doc = "目标工作目录（操作非当前 cwd 的 projectSettings/localSettings）"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub directory: Option<String>,
    #[doc = "目标 workspace ID（与 directory 二选一，通过 workspaceId 反查 cwd）"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub workspace: Option<String>,
}

#[doc = "POST /permission/rules (`permission.rules.add`)."]
pub type PermissionRulesAddBody = crate::requests::permission::PermissionRuleAddRequest;

#[doc = "DELETE /permission/rules (`permission.rules.delete`)."]
pub type PermissionRulesDeleteBody = crate::requests::permission::PermissionRuleDeleteRequest;
