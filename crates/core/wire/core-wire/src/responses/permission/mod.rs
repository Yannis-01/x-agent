mod native;
pub use native::*;

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum PermissionRequestStatus {
    #[serde(rename = "pending")]
    Pending,
}

#[doc = "PermissionRequestSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct PermissionRequest {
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
    #[schemars(required)]
    #[serde(
        rename = "callID",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub call_id: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub title: Option<String>,
    #[schemars(required, extend("propertyNames" = {"type":"string"}), transform = crate::openapi_support::open_properties)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub metadata: Option<::std::collections::BTreeMap<String, ::serde_json::Value>>,
    #[schemars(required, transform = crate::openapi_support::object_schema)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub permission: Option<::serde_json::Value>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    #[schemars(transform = crate::openapi_support::unconstrained_items)]
    pub patterns: Option<Vec<::serde_json::Value>>,
    pub status: PermissionRequestStatus,
    #[schemars(with = "crate::openapi_support::Nullable<String>")]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub agent_id: Option<Option<String>>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub agent_name: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub agent_color: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub is_danger: Option<bool>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub virtual_tool: Option<String>,
}

#[doc = "PermissionRequestArraySchema"]
pub type PermissionRequestArray = Vec<crate::responses::permission::PermissionRequest>;

#[doc = "PermissionRequestArraySchema"]
#[derive(schemars::JsonSchema)]
#[schemars(rename = "PermissionRequestArray", extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
pub struct PermissionRequestArraySchema(pub PermissionRequestArray);

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum PermissionRuleItemRuleBehavior {
    #[serde(rename = "allow")]
    Allow,
    #[serde(rename = "deny")]
    Deny,
    #[serde(rename = "ask")]
    Ask,
}

#[doc = "解析后的规则值"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct PermissionRuleItemRuleValue {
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
}

#[doc = "PermissionRuleItemSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct PermissionRuleItem {
    #[doc = "规则来源"]
    pub source: String,
    #[serde(rename = "ruleBehavior")]
    pub rule_behavior: PermissionRuleItemRuleBehavior,
    #[doc = "解析后的规则值"]
    #[serde(rename = "ruleValue")]
    pub rule_value: PermissionRuleItemRuleValue,
    #[doc = "磁盘原始字符串（用于精确匹配删除）"]
    #[serde(rename = "rawRuleString")]
    pub raw_rule_string: String,
    #[doc = "该源是否可编辑"]
    pub editable: bool,
}

#[doc = "PermissionRulesListResponseSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct PermissionRulesListResponse {
    pub rules: Vec<crate::responses::permission::PermissionRuleItem>,
}

#[doc = "PermissionRuleAddResponseSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct PermissionRuleAddResponse {
    pub success: bool,
    pub rule: crate::responses::permission::PermissionRuleItem,
}

#[doc = "GET /permission (`permission.list`). 200 application/json. Pending permission request list"]
pub type PermissionListResponse200 = crate::responses::permission::PermissionRequestArray;

#[doc = "POST /permission/{requestID}/reply (`permission.reply`). 200 application/json. Permission reply result"]
pub type PermissionReplyResponse200 = crate::responses::instance::BooleanResponse;

#[doc = "GET /permission/rules (`permission.rules.list`). 200 application/json. All permission rules from all settings sources, with per-rule metadata (source, editable, rawRuleString)"]
pub type PermissionRulesListResponse200 = crate::responses::permission::PermissionRulesListResponse;

#[doc = "POST /permission/rules (`permission.rules.add`). 200 application/json. The added permission rule with metadata"]
pub type PermissionRulesAddResponse200 = crate::responses::permission::PermissionRuleAddResponse;

#[doc = "DELETE /permission/rules (`permission.rules.delete`). 200 application/json. Whether the rule was successfully deleted"]
pub type PermissionRulesDeleteResponse200 = crate::responses::instance::BooleanResponse;
