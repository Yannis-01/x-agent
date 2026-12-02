#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
pub enum PermissionModeInput {
    #[serde(rename = "default")]
    Default,
    #[serde(rename = "acceptEdits")]
    AcceptEdits,
    #[serde(rename = "bypassPermissions")]
    BypassPermissions,
    #[serde(rename = "dontAsk")]
    DontAsk,
    #[serde(rename = "plan")]
    Plan,
    #[serde(rename = "auto")]
    Auto,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ThinkingConfigEnabledType {
    #[serde(rename = "enabled")]
    Enabled,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ThinkingConfigEnabled {
    #[serde(rename = "type")]
    pub field_type: ThinkingConfigEnabledType,
    #[doc = "Thinking budget in tokens. Only effective when type=\"enabled\". Defaults to 10000 when type=\"enabled\" is specified without budget_tokens."]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("exclusiveMinimum" = 0, "maximum" = 9007199254740991_i64))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub budget_tokens: Option<i64>,
    #[serde(
        flatten,
        serialize_with = "ThinkingConfigEnabled::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ThinkingConfigEnabled {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["type", "budget_tokens"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ThinkingConfigEnabled {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ThinkingConfigEnabled")
            .field("field_type", &self.field_type)
            .field("budget_tokens", &self.budget_tokens)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ThinkingConfigDisabledType {
    #[serde(rename = "disabled")]
    Disabled,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ThinkingConfigDisabled {
    #[serde(rename = "type")]
    pub field_type: ThinkingConfigDisabledType,
    #[serde(
        flatten,
        serialize_with = "ThinkingConfigDisabled::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ThinkingConfigDisabled {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(fields, &["type"], serializer)
    }
}
impl ::std::fmt::Debug for ThinkingConfigDisabled {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ThinkingConfigDisabled")
            .field("field_type", &self.field_type)
            .finish_non_exhaustive()
    }
}

#[doc = "Controls extended thinking ( Chain-of-Thought / reasoning ) behavior during the prompt. When omitted, the system defaults to { type: \"adaptive\" } to align with the CLI REPL default (adaptive mode uses no-budget thinking when the model supports it, falling back to enabled + model default budget otherwise). Pass { type: \"disabled\" } to explicitly disable thinking."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(untagged)]
pub enum ThinkingConfig {
    Enabled(ThinkingConfigEnabled),
    Disabled(ThinkingConfigDisabled),
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct PromptAsyncRequestModel {
    #[serde(rename = "providerID")]
    pub provider_id: String,
    #[serde(rename = "modelID")]
    pub model_id: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum PromptAsyncRequestFormatTextType {
    #[serde(rename = "text")]
    Text,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct PromptAsyncRequestFormatText {
    #[serde(rename = "type")]
    pub field_type: PromptAsyncRequestFormatTextType,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum PromptAsyncRequestFormatJsonSchemaType {
    #[serde(rename = "json_schema")]
    JsonSchema,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct PromptAsyncRequestFormatJsonSchema {
    #[serde(rename = "type")]
    pub field_type: PromptAsyncRequestFormatJsonSchemaType,
    #[schemars(extend("propertyNames" = {"type":"string"}), transform = crate::openapi_support::open_properties)]
    pub schema: ::std::collections::BTreeMap<String, ::serde_json::Value>,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        rename = "retryCount",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub retry_count: Option<f64>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(untagged)]
pub enum PromptAsyncRequestFormat {
    Text(PromptAsyncRequestFormatText),
    JsonSchema(PromptAsyncRequestFormatJsonSchema),
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum PromptAsyncRequestAccessMode {
    #[serde(rename = "read")]
    Read,
    #[serde(rename = "write")]
    Write,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum PromptAsyncRequestPartsItemTextType {
    #[serde(rename = "text")]
    Text,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct PromptAsyncRequestPartsItemText {
    #[serde(rename = "type")]
    pub field_type: PromptAsyncRequestPartsItemTextType,
    pub text: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum PromptAsyncRequestPartsItemFileType {
    #[serde(rename = "file")]
    File,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct PromptAsyncRequestPartsItemFile {
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub id: Option<String>,
    #[serde(rename = "type")]
    pub field_type: PromptAsyncRequestPartsItemFileType,
    pub mime: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub filename: Option<String>,
    pub url: String,
    #[schemars(required, extend("propertyNames" = {"type":"string"}), transform = crate::openapi_support::open_properties)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub source: Option<::std::collections::BTreeMap<String, ::serde_json::Value>>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum PromptAsyncRequestPartsItemAgentType {
    #[serde(rename = "agent")]
    Agent,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::open_properties)]
pub struct PromptAsyncRequestPartsItemAgent {
    #[serde(rename = "type")]
    pub field_type: PromptAsyncRequestPartsItemAgentType,
    pub name: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub prompt: Option<String>,
    #[serde(
        flatten,
        serialize_with = "PromptAsyncRequestPartsItemAgent::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl PromptAsyncRequestPartsItemAgent {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["type", "name", "prompt"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for PromptAsyncRequestPartsItemAgent {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("PromptAsyncRequestPartsItemAgent")
            .field("field_type", &self.field_type)
            .field("name", &self.name)
            .field("prompt", &self.prompt)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum PromptAsyncRequestPartsItemSubtaskType {
    #[serde(rename = "subtask")]
    Subtask,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::open_properties)]
pub struct PromptAsyncRequestPartsItemSubtask {
    #[serde(rename = "type")]
    pub field_type: PromptAsyncRequestPartsItemSubtaskType,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub description: Option<String>,
    #[serde(
        flatten,
        serialize_with = "PromptAsyncRequestPartsItemSubtask::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl PromptAsyncRequestPartsItemSubtask {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["type", "description"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for PromptAsyncRequestPartsItemSubtask {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("PromptAsyncRequestPartsItemSubtask")
            .field("field_type", &self.field_type)
            .field("description", &self.description)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(untagged)]
pub enum PromptAsyncRequestPartsItem {
    Text(PromptAsyncRequestPartsItemText),
    File(PromptAsyncRequestPartsItemFile),
    #[schemars(transform = crate::openapi_support::open_properties)]
    Agent(PromptAsyncRequestPartsItemAgent),
    #[schemars(transform = crate::openapi_support::open_properties)]
    Subtask(PromptAsyncRequestPartsItemSubtask),
}

#[doc = "输入类型：prompt=提示词型（缺省，可被内核轮界消费注入下一轮上下文）；command=指令型（内核 drain 跳过、留队，由客户端 idle 后弹出本地执行）。SDK/headless 客户端不传，缺省 prompt，行为与现状一致"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum PromptAsyncRequestInputType {
    #[serde(rename = "prompt")]
    Prompt,
    #[serde(rename = "command")]
    Command,
}

#[doc = "PromptAsyncRequestSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct PromptAsyncRequest {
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
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub model: Option<PromptAsyncRequestModel>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub agent: Option<String>,
    #[schemars(required)]
    #[serde(
        rename = "noReply",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub no_reply: Option<bool>,
    #[schemars(required, extend("propertyNames" = {"type":"string"}))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub tools: Option<::std::collections::BTreeMap<String, bool>>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub format: Option<PromptAsyncRequestFormat>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub system: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub append_system_prompt: Option<String>,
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
    pub access_mode: Option<PromptAsyncRequestAccessMode>,
    pub parts: Vec<PromptAsyncRequestPartsItem>,
    #[schemars(with = "crate::requests::prompt::ThinkingConfig")]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub thinking_config: Option<crate::requests::prompt::ThinkingConfig>,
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
    pub shell_mode: Option<bool>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub queued: Option<bool>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub allowed_tools: Option<Vec<String>>,
    #[schemars(required)]
    #[serde(
        rename = "isMeta",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub is_meta: Option<bool>,
    #[schemars(required)]
    #[serde(
        rename = "isAutoWakeUp",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub is_auto_wake_up: Option<bool>,
    #[doc = "输入类型：prompt=提示词型（缺省，可被内核轮界消费注入下一轮上下文）；command=指令型（内核 drain 跳过、留队，由客户端 idle 后弹出本地执行）。SDK/headless 客户端不传，缺省 prompt，行为与现状一致"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub input_type: Option<PromptAsyncRequestInputType>,
}

#[doc = "PreemptCancelRequestSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct PreemptCancelRequest {
    #[doc = "待撤销的队列条目 uuid 数组（非空）——多条一次撤销，兼容单个"]
    #[schemars(transform = crate::openapi_support::nonempty_strings, extend("minItems" = 1))]
    #[serde(
        rename = "commandUuids",
        with = "crate::openapi_support::command_uuids"
    )]
    #[schemars(with = "Vec<String>")]
    pub command_uuids: Vec<String>,
}

#[doc = "GET /session/{sessionID}/prompt/{promptID}/status (`session.prompt_status`)."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct SessionPromptStatusPath {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "promptID")]
    pub prompt_id: String,
}

#[doc = "GET /session/{sessionID}/prompt/{promptID}/status (`session.prompt_status`)."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct SessionPromptStatusQuery {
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

#[doc = "POST /session/{sessionID}/abort (`session.abort`)."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct SessionAbortPath {
    #[serde(rename = "sessionID")]
    pub session_id: String,
}

#[doc = "POST /session/{sessionID}/abort (`session.abort`)."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct SessionAbortQuery {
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

#[doc = "POST /session/{sessionID}/prompt_async (`session.prompt_async`)."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct SessionPromptAsyncPath {
    #[serde(rename = "sessionID")]
    pub session_id: String,
}

#[doc = "POST /session/{sessionID}/prompt_async (`session.prompt_async`)."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct SessionPromptAsyncQuery {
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

#[doc = "POST /session/{sessionID}/prompt_async (`session.prompt_async`)."]
pub type SessionPromptAsyncBody = crate::requests::prompt::PromptAsyncRequest;

#[doc = "POST /session/{sessionID}/preempt_cancel (`session.preempt_cancel`)."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct SessionPreemptCancelPath {
    #[serde(rename = "sessionID")]
    pub session_id: String,
}

#[doc = "POST /session/{sessionID}/preempt_cancel (`session.preempt_cancel`)."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct SessionPreemptCancelQuery {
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

#[doc = "POST /session/{sessionID}/preempt_cancel (`session.preempt_cancel`)."]
pub type SessionPreemptCancelBody = crate::requests::prompt::PreemptCancelRequest;
