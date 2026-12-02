#[doc = "Persisted effort level for supported models."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum ConfigPatchEffortLevel {
    #[serde(rename = "low")]
    Low,
    #[serde(rename = "medium")]
    Medium,
    #[serde(rename = "high")]
    High,
    #[serde(rename = "max")]
    Max,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum ConfigPatchAgentValueMode {
    #[serde(rename = "subagent")]
    Subagent,
    #[serde(rename = "primary")]
    Primary,
    #[serde(rename = "all")]
    All,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum ConfigPatchAgentValueColorVariant2 {
    #[serde(rename = "primary")]
    Primary,
    #[serde(rename = "secondary")]
    Secondary,
    #[serde(rename = "accent")]
    Accent,
    #[serde(rename = "success")]
    Success,
    #[serde(rename = "warning")]
    Warning,
    #[serde(rename = "error")]
    Error,
    #[serde(rename = "info")]
    Info,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::unrestricted_string_first)]
#[serde(untagged)]
pub enum ConfigPatchAgentValueColor {
    Variant2(ConfigPatchAgentValueColorVariant2),
    Variant1(String),
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::open_properties)]
pub struct ConfigPatchAgentValue {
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
    pub variant: Option<String>,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub temperature: Option<f64>,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub top_p: Option<f64>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub prompt: Option<String>,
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
    pub disable: Option<bool>,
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
    pub mode: Option<ConfigPatchAgentValueMode>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub hidden: Option<bool>,
    #[schemars(required, extend("propertyNames" = {"type":"string"}), transform = crate::openapi_support::open_properties)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub options: Option<::std::collections::BTreeMap<String, ::serde_json::Value>>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub color: Option<ConfigPatchAgentValueColor>,
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("exclusiveMinimum" = 0, "maximum" = 9007199254740991_i64))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub steps: Option<i64>,
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("exclusiveMinimum" = 0, "maximum" = 9007199254740991_i64))]
    #[serde(
        rename = "maxSteps",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub max_steps: Option<i64>,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchAgentValue::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchAgentValue {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &[
                "model",
                "variant",
                "temperature",
                "top_p",
                "prompt",
                "tools",
                "disable",
                "description",
                "mode",
                "hidden",
                "options",
                "color",
                "steps",
                "maxSteps",
            ],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchAgentValue {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchAgentValue")
            .field("model", &self.model)
            .field("variant", &self.variant)
            .field("temperature", &self.temperature)
            .field("top_p", &self.top_p)
            .field("prompt", &self.prompt)
            .field("tools", &self.tools)
            .field("disable", &self.disable)
            .field("description", &self.description)
            .field("mode", &self.mode)
            .field("hidden", &self.hidden)
            .field("options", &self.options)
            .field("color", &self.color)
            .field("steps", &self.steps)
            .field("max_steps", &self.max_steps)
            .finish_non_exhaustive()
    }
}

#[doc = "Prompt Optimizer configuration for /optimize command"]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchPromptOptimizer {
    #[doc = "Whether /optimize command is enabled"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub enabled: Option<bool>,
    #[doc = "Optimization timeout in milliseconds"]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("exclusiveMinimum" = 0, "maximum" = 9007199254740991_i64))]
    #[serde(
        rename = "timeoutMs",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub timeout_ms: Option<i64>,
    #[doc = "Maximum output character count"]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("exclusiveMinimum" = 0, "maximum" = 9007199254740991_i64))]
    #[serde(
        rename = "maxOutputChars",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub max_output_chars: Option<i64>,
    #[doc = "Whether to report telemetry events"]
    #[schemars(required)]
    #[serde(
        rename = "telemetryEnabled",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub telemetry_enabled: Option<bool>,
    #[doc = "Whether to include recent conversation context"]
    #[schemars(required)]
    #[serde(
        rename = "includeRecentConversation",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub include_recent_conversation: Option<bool>,
    #[doc = "Number of turns to include (1 turn = 1 user + 1 assistant), 0 means no context"]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("minimum" = 0, "maximum" = 9007199254740991_i64))]
    #[serde(
        rename = "recentConversationTurns",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub recent_conversation_turns: Option<i64>,
    #[doc = "Keyboard shortcut to trigger /optimize (e.g. 'ctrl+d'), empty string for none"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub shortcut: Option<String>,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchPromptOptimizer::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchPromptOptimizer {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &[
                "enabled",
                "timeoutMs",
                "maxOutputChars",
                "telemetryEnabled",
                "includeRecentConversation",
                "recentConversationTurns",
                "shortcut",
            ],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchPromptOptimizer {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchPromptOptimizer")
            .field("enabled", &self.enabled)
            .field("timeout_ms", &self.timeout_ms)
            .field("max_output_chars", &self.max_output_chars)
            .field("telemetry_enabled", &self.telemetry_enabled)
            .field(
                "include_recent_conversation",
                &self.include_recent_conversation,
            )
            .field("recent_conversation_turns", &self.recent_conversation_turns)
            .field("shortcut", &self.shortcut)
            .finish_non_exhaustive()
    }
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchModelErrorHandlingRetry {
    #[doc = "Maximum retry attempts (0-100)"]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("default" = 10, "minimum" = 0, "maximum" = 100))]
    #[serde(
        rename = "retryMaxAttempts",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub retry_max_attempts: Option<i64>,
    #[doc = "Wait for quota reset on TPH/TPD token rate limits. Default true."]
    #[schemars(required, extend("default" = true))]
    #[serde(
        rename = "retryWhenQuotaRecovery",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub retry_when_quota_recovery: Option<bool>,
    #[doc = "Maximum wait time in seconds for quota recovery (default 86400 = 24h)"]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("default" = 86400, "minimum" = 0, "maximum" = 9007199254740991_i64))]
    #[serde(
        rename = "quotaRecoveryMaxWaitSeconds",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub quota_recovery_max_wait_seconds: Option<i64>,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchModelErrorHandlingRetry::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchModelErrorHandlingRetry {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &[
                "retryMaxAttempts",
                "retryWhenQuotaRecovery",
                "quotaRecoveryMaxWaitSeconds",
            ],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchModelErrorHandlingRetry {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchModelErrorHandlingRetry")
            .field("retry_max_attempts", &self.retry_max_attempts)
            .field("retry_when_quota_recovery", &self.retry_when_quota_recovery)
            .field(
                "quota_recovery_max_wait_seconds",
                &self.quota_recovery_max_wait_seconds,
            )
            .finish_non_exhaustive()
    }
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchModelErrorHandlingModelSwitchSwitchBack {
    #[doc = "Enable switch-back to original model"]
    #[schemars(required, extend("default" = false))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub enabled: Option<bool>,
    #[doc = "Delay in ms before attempting switch-back (default 3600000ms = 1h)"]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("default" = 3600000, "minimum" = 0, "maximum" = 9007199254740991_i64))]
    #[serde(
        rename = "delayMs",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub delay_ms: Option<i64>,
    #[doc = "Maximum switch-back attempts before giving up (default 3)"]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("default" = 3, "minimum" = 0, "maximum" = 9007199254740991_i64))]
    #[serde(
        rename = "maxAttempts",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub max_attempts: Option<i64>,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchModelErrorHandlingModelSwitchSwitchBack::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchModelErrorHandlingModelSwitchSwitchBack {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["enabled", "delayMs", "maxAttempts"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchModelErrorHandlingModelSwitchSwitchBack {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchModelErrorHandlingModelSwitchSwitchBack")
            .field("enabled", &self.enabled)
            .field("delay_ms", &self.delay_ms)
            .field("max_attempts", &self.max_attempts)
            .finish_non_exhaustive()
    }
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchModelErrorHandlingModelSwitch {
    #[doc = "Enable config-driven model switch (non-Auto models only)"]
    #[schemars(required, extend("default" = false))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub enabled: Option<bool>,
    #[doc = "Custom model ID list to switch through in order. Empty array falls back to ENTERPRISE_TIER_ORDER upgrade."]
    #[schemars(required, extend("default" = []))]
    #[serde(
        rename = "switchChain",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub switch_chain: Option<Vec<String>>,
    #[schemars(required)]
    #[serde(
        rename = "switchBack",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub switch_back: Option<ConfigPatchModelErrorHandlingModelSwitchSwitchBack>,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchModelErrorHandlingModelSwitch::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchModelErrorHandlingModelSwitch {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["enabled", "switchChain", "switchBack"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchModelErrorHandlingModelSwitch {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchModelErrorHandlingModelSwitch")
            .field("enabled", &self.enabled)
            .field("switch_chain", &self.switch_chain)
            .field("switch_back", &self.switch_back)
            .finish_non_exhaustive()
    }
}

#[doc = "Model error handling configuration: retry strategy, model switch, switchBack. All fields optional; defaults align with existing hardcoded behavior for zero behavior change."]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchModelErrorHandling {
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub retry: Option<ConfigPatchModelErrorHandlingRetry>,
    #[schemars(required)]
    #[serde(
        rename = "modelSwitch",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub model_switch: Option<ConfigPatchModelErrorHandlingModelSwitch>,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchModelErrorHandling::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchModelErrorHandling {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["retry", "modelSwitch"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchModelErrorHandling {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchModelErrorHandling")
            .field("retry", &self.retry)
            .field("model_switch", &self.model_switch)
            .finish_non_exhaustive()
    }
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::open_properties)]
pub struct ConfigPatchProvidersValueModelsValueVariantsValue {
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub disabled: Option<bool>,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchProvidersValueModelsValueVariantsValue::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchProvidersValueModelsValueVariantsValue {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(fields, &["disabled"], serializer)
    }
}
impl ::std::fmt::Debug for ConfigPatchProvidersValueModelsValueVariantsValue {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchProvidersValueModelsValueVariantsValue")
            .field("disabled", &self.disabled)
            .finish_non_exhaustive()
    }
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::open_properties)]
pub struct ConfigPatchProvidersValueModelsValue {
    #[schemars(required, extend("propertyNames" = {"type":"string"}))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub variants: Option<
        ::std::collections::BTreeMap<String, ConfigPatchProvidersValueModelsValueVariantsValue>,
    >,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchProvidersValueModelsValue::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchProvidersValueModelsValue {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(fields, &["variants"], serializer)
    }
}
impl ::std::fmt::Debug for ConfigPatchProvidersValueModelsValue {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchProvidersValueModelsValue")
            .field("variants", &self.variants)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(untagged)]
pub enum ConfigPatchProvidersValueOptionsTimeout {
    #[schemars(transform = crate::openapi_support::without_number_format, extend("exclusiveMinimum" = 0, "maximum" = 9007199254740991_i64))]
    Variant1(i64),
    Variant2(crate::LiteralBool<false>),
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::open_properties)]
pub struct ConfigPatchProvidersValueOptions {
    #[schemars(required)]
    #[serde(
        rename = "apiKey",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub api_key: Option<String>,
    #[schemars(required)]
    #[serde(
        rename = "baseURL",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub base_url: Option<String>,
    #[schemars(required)]
    #[serde(
        rename = "enterpriseUrl",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub enterprise_url: Option<String>,
    #[schemars(required)]
    #[serde(
        rename = "setCacheKey",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub set_cache_key: Option<bool>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub timeout: Option<ConfigPatchProvidersValueOptionsTimeout>,
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("exclusiveMinimum" = 0, "maximum" = 9007199254740991_i64))]
    #[serde(
        rename = "chunkTimeout",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub chunk_timeout: Option<i64>,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchProvidersValueOptions::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchProvidersValueOptions {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &[
                "apiKey",
                "baseURL",
                "enterpriseUrl",
                "setCacheKey",
                "timeout",
                "chunkTimeout",
            ],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchProvidersValueOptions {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchProvidersValueOptions")
            .field("base_url", &self.base_url)
            .field("enterprise_url", &self.enterprise_url)
            .field("set_cache_key", &self.set_cache_key)
            .field("timeout", &self.timeout)
            .field("chunk_timeout", &self.chunk_timeout)
            .finish_non_exhaustive()
    }
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::open_properties)]
pub struct ConfigPatchProvidersValue {
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub whitelist: Option<Vec<String>>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub blacklist: Option<Vec<String>>,
    #[schemars(required, extend("propertyNames" = {"type":"string"}))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub models: Option<::std::collections::BTreeMap<String, ConfigPatchProvidersValueModelsValue>>,
    #[schemars(required, transform = crate::openapi_support::open_properties)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub options: Option<ConfigPatchProvidersValueOptions>,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchProvidersValue::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchProvidersValue {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["whitelist", "blacklist", "models", "options"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchProvidersValue {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchProvidersValue")
            .field("whitelist", &self.whitelist)
            .field("blacklist", &self.blacklist)
            .field("models", &self.models)
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}
