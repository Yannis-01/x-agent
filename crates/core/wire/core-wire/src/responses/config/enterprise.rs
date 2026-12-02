#[doc = "Enterprise API protocol. Use \"openai\" for OpenAI-compatible gateways and \"ant\" for Ant-compatible gateways."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum ConfigInfoEnterpriseProtocol {
    #[serde(rename = "openai")]
    Openai,
    #[serde(rename = "anthropic")]
    Anthropic,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoEnterpriseAutoModelsItemRoutes {
    #[doc = "Large/capable model used for main, deepModel, best, and fallback calls."]
    #[schemars(extend("minLength" = 1))]
    pub large: String,
    #[doc = "Optional medium model used for mainModel-equivalent calls."]
    #[schemars(required, extend("minLength" = 1))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub medium: Option<String>,
    #[doc = "Small/fast model used for smallModel-equivalent calls."]
    #[schemars(extend("minLength" = 1))]
    pub small: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoEnterpriseAutoModelsItemLanguageRoutesValue {
    #[doc = "Large/capable model used for main, deepModel, best, and fallback calls."]
    #[schemars(required, extend("minLength" = 1))]
    pub large: String,
    #[doc = "Optional medium model used for mainModel-equivalent calls."]
    #[schemars(required, extend("minLength" = 1))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub medium: Option<String>,
    #[doc = "Small/fast model used for smallModel-equivalent calls."]
    #[schemars(required, extend("minLength" = 1))]
    pub small: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoEnterpriseAutoModelsItem {
    #[doc = "Logical auto model identifier shown in model pickers."]
    #[schemars(extend("minLength" = 1))]
    pub id: String,
    #[doc = "Optional display label for the logical auto model."]
    #[schemars(required, extend("minLength" = 1))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub label: Option<String>,
    pub routes: ConfigInfoEnterpriseAutoModelsItemRoutes,
    #[doc = "Per-language model routes. Key is language identifier (e.g. \"PYTHON\", \"JAVA\"). When a language tier is present it takes precedence over the default routes; missing tiers fall back to the default routes."]
    #[schemars(required, extend("propertyNames" = {"type":"string","minLength":1}))]
    #[serde(
        rename = "languageRoutes",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub language_routes: Option<
        ::std::collections::BTreeMap<String, ConfigInfoEnterpriseAutoModelsItemLanguageRoutesValue>,
    >,
}

#[doc = "Persisted effort level for supported models."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum ConfigInfoEnterpriseEffortLevel {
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
#[serde(deny_unknown_fields)]
pub struct ConfigInfoEnterpriseModelCapabilitiesValue {
    #[doc = "Context window size (input tokens) for this model."]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("exclusiveMinimum" = 0, "maximum" = 9007199254740991_i64))]
    #[serde(
        rename = "contextWindow",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub context_window: Option<i64>,
    #[doc = "Maximum output tokens for this model."]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("exclusiveMinimum" = 0, "maximum" = 9007199254740991_i64))]
    #[serde(
        rename = "maxOutputTokens",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub max_output_tokens: Option<i64>,
}

#[doc = "Enterprise API protocol. Use \"openai\" for OpenAI-compatible gateways and \"ant\" for Ant-compatible gateways."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum ConfigInfoEnterpriseProvidersValueProtocol {
    #[serde(rename = "openai")]
    Openai,
    #[serde(rename = "anthropic")]
    Anthropic,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoEnterpriseProvidersValueAutoModelsItemRoutes {
    #[doc = "Large/capable model used for main, deepModel, best, and fallback calls."]
    #[schemars(extend("minLength" = 1))]
    pub large: String,
    #[doc = "Optional medium model used for mainModel-equivalent calls."]
    #[schemars(required, extend("minLength" = 1))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub medium: Option<String>,
    #[doc = "Small/fast model used for smallModel-equivalent calls."]
    #[schemars(extend("minLength" = 1))]
    pub small: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoEnterpriseProvidersValueAutoModelsItemLanguageRoutesValue {
    #[doc = "Large/capable model used for main, deepModel, best, and fallback calls."]
    #[schemars(required, extend("minLength" = 1))]
    pub large: String,
    #[doc = "Optional medium model used for mainModel-equivalent calls."]
    #[schemars(required, extend("minLength" = 1))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub medium: Option<String>,
    #[doc = "Small/fast model used for smallModel-equivalent calls."]
    #[schemars(required, extend("minLength" = 1))]
    pub small: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoEnterpriseProvidersValueAutoModelsItem {
    #[doc = "Logical auto model identifier shown in model pickers."]
    #[schemars(extend("minLength" = 1))]
    pub id: String,
    #[doc = "Optional display label for the logical auto model."]
    #[schemars(required, extend("minLength" = 1))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub label: Option<String>,
    pub routes: ConfigInfoEnterpriseProvidersValueAutoModelsItemRoutes,
    #[doc = "Per-language model routes. Key is language identifier (e.g. \"PYTHON\", \"JAVA\"). When a language tier is present it takes precedence over the default routes; missing tiers fall back to the default routes."]
    #[schemars(required, extend("propertyNames" = {"type":"string","minLength":1}))]
    #[serde(
        rename = "languageRoutes",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub language_routes: Option<
        ::std::collections::BTreeMap<
            String,
            ConfigInfoEnterpriseProvidersValueAutoModelsItemLanguageRoutesValue,
        >,
    >,
}

#[doc = "Persisted effort level for supported models."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum ConfigInfoEnterpriseProvidersValueEffortLevel {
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
#[serde(deny_unknown_fields)]
pub struct ConfigInfoEnterpriseProvidersValueModelCapabilitiesValue {
    #[doc = "Context window size (input tokens) for this model."]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("exclusiveMinimum" = 0, "maximum" = 9007199254740991_i64))]
    #[serde(
        rename = "contextWindow",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub context_window: Option<i64>,
    #[doc = "Maximum output tokens for this model."]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("exclusiveMinimum" = 0, "maximum" = 9007199254740991_i64))]
    #[serde(
        rename = "maxOutputTokens",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub max_output_tokens: Option<i64>,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoEnterpriseProvidersValue {
    #[doc = "Enterprise provider identity. Use \"deepseek\", \"gpt\", or \"minimax\" to enable provider-specific OpenAI-compatible behavior."]
    #[schemars(required, extend("minLength" = 1))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub provider: Option<String>,
    #[doc = "Enterprise API protocol. Use \"openai\" for OpenAI-compatible gateways and \"ant\" for Ant-compatible gateways."]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub protocol: Option<ConfigInfoEnterpriseProvidersValueProtocol>,
    #[doc = "When true, the provider is disabled at runtime and hidden from routing. Toggled by provider.disable/enable CRUD operations."]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub disabled: Option<bool>,
    #[doc = "Enterprise API base URL for OpenAI-compatible gateways."]
    #[schemars(required)]
    #[serde(
        rename = "apiBaseUrl",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub api_base_url: Option<String>,
    #[doc = "Enterprise API base URL for Ant-compatible gateways."]
    #[schemars(required)]
    #[serde(
        rename = "anthropicBaseUrl",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub anthropic_base_url: Option<String>,
    #[doc = "Enterprise API key used to authenticate requests."]
    #[schemars(required)]
    #[serde(
        rename = "apiKey",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub api_key: Option<String>,
    #[doc = "Encrypted API key stored via crypto. Takes precedence over apiKey during reading."]
    #[schemars(required)]
    #[serde(
        rename = "encryptedApiKey",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub encrypted_api_key: Option<String>,
    #[doc = "Default enterprise main model identifier."]
    #[schemars(required)]
    #[serde(
        rename = "mainModel",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub main_model: Option<String>,
    #[doc = "Enterprise small/fast model identifier."]
    #[schemars(required)]
    #[serde(
        rename = "smallModel",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub small_model: Option<String>,
    #[doc = "Enterprise deep/reasoning model identifier."]
    #[schemars(required)]
    #[serde(
        rename = "deepModel",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub deep_model: Option<String>,
    #[doc = "Enterprise vision/multimodal model identifier."]
    #[schemars(required)]
    #[serde(
        rename = "vlModel",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub vl_model: Option<String>,
    #[doc = "Provider-scoped logical auto models and route targets."]
    #[schemars(required)]
    #[serde(
        rename = "autoModels",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub auto_models: Option<Vec<ConfigInfoEnterpriseProvidersValueAutoModelsItem>>,
    #[doc = "Sampling temperature for main model requests. Range: 0 to 2. Ignored when thinking is enabled; compatible providers may clamp values above 1."]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("minimum" = 0, "maximum" = 2))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub temperature: Option<f64>,
    #[doc = "Top-p sampling value for providers that support it."]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("minimum" = 0, "maximum" = 1))]
    #[serde(
        rename = "topP",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub top_p: Option<f64>,
    #[doc = "Frequency penalty for providers that support it."]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("minimum" = -2, "maximum" = 2))]
    #[serde(
        rename = "frequencyPenalty",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub frequency_penalty: Option<f64>,
    #[doc = "Presence penalty for providers that support it."]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("minimum" = -2, "maximum" = 2))]
    #[serde(
        rename = "presencePenalty",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub presence_penalty: Option<f64>,
    #[doc = "When false, thinking is disabled. When absent or true, thinking is enabled automatically for supported models."]
    #[schemars(required)]
    #[serde(
        rename = "alwaysThinkingEnabled",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub always_thinking_enabled: Option<bool>,
    #[doc = "When true, subagent thinking is disabled to control output token cost. When absent or false, subagent thinking inherits the parent's thinking config."]
    #[schemars(required)]
    #[serde(
        rename = "disableSubagentThinking",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub disable_subagent_thinking: Option<bool>,
    #[doc = "When true, preserve block-level cache_control metadata when translating Ant requests to OpenAI-compatible enterprise gateways. Leave false/absent for providers that reject unknown content block metadata."]
    #[schemars(required)]
    #[serde(
        rename = "preserveOpenAICompatibleCacheControl",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub preserve_open_ai_compatible_cache_control: Option<bool>,
    #[doc = "Optional model allowlist for preserveOpenAICompatibleCacheControl. Supports exact names and * wildcards, for example [\"qwen3-*\", \"gpt-5.5\"]. When absent, the preserve flag applies to all resolved enterprise models."]
    #[schemars(required, transform = crate::openapi_support::nonempty_strings)]
    #[serde(
        rename = "preserveOpenAICompatibleCacheControlModels",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub preserve_open_ai_compatible_cache_control_models: Option<Vec<String>>,
    #[doc = "Persisted effort level for supported models."]
    #[schemars(required)]
    #[serde(
        rename = "effortLevel",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub effort_level: Option<ConfigInfoEnterpriseProvidersValueEffortLevel>,
    #[doc = "Per-model capabilities keyed by model ID. Overrides default heuristics for contextWindow and maxOutputTokens."]
    #[schemars(required, extend("propertyNames" = {"type":"string","minLength":1}))]
    #[serde(
        rename = "modelCapabilities",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub model_capabilities: Option<
        ::std::collections::BTreeMap<
            String,
            ConfigInfoEnterpriseProvidersValueModelCapabilitiesValue,
        >,
    >,
    #[doc = "Per-provider custom HTTP headers injected into LLM API requests. Same-name keys override global CODEAGENT3_CUSTOM_HEADERS and enterprise auth headers. Only string values are merged at runtime; non-string values are ignored."]
    #[schemars(required, extend("propertyNames" = {"type":"string"}))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub headers: Option<::std::collections::BTreeMap<String, String>>,
    #[doc = "When true, openaiBody.metadata = antBody.metadata passthrough is executed in the OpenAI fetch adapter. When absent or false, metadata is not forwarded. Default: false."]
    #[schemars(required)]
    #[serde(
        rename = "passthroughMetadata",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub passthrough_metadata: Option<bool>,
    #[doc = "When true and isCustom=true, the OpenAI fetch adapter strips enable_thinking passthrough for the custom model. When absent or false, enable_thinking is forwarded as-is. Default: false."]
    #[schemars(required)]
    #[serde(
        rename = "stripEnableThinkingForCustomModel",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub strip_enable_thinking_for_custom_model: Option<bool>,
}
impl ::std::fmt::Debug for ConfigInfoEnterpriseProvidersValue {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigInfoEnterpriseProvidersValue")
            .field("provider", &self.provider)
            .field("protocol", &self.protocol)
            .field("disabled", &self.disabled)
            .field("api_base_url", &self.api_base_url)
            .field("anthropic_base_url", &self.anthropic_base_url)
            .field("encrypted_api_key", &self.encrypted_api_key)
            .field("main_model", &self.main_model)
            .field("small_model", &self.small_model)
            .field("deep_model", &self.deep_model)
            .field("vl_model", &self.vl_model)
            .field("auto_models", &self.auto_models)
            .field("temperature", &self.temperature)
            .field("top_p", &self.top_p)
            .field("frequency_penalty", &self.frequency_penalty)
            .field("presence_penalty", &self.presence_penalty)
            .field("always_thinking_enabled", &self.always_thinking_enabled)
            .field("disable_subagent_thinking", &self.disable_subagent_thinking)
            .field(
                "preserve_open_ai_compatible_cache_control",
                &self.preserve_open_ai_compatible_cache_control,
            )
            .field(
                "preserve_open_ai_compatible_cache_control_models",
                &self.preserve_open_ai_compatible_cache_control_models,
            )
            .field("effort_level", &self.effort_level)
            .field("model_capabilities", &self.model_capabilities)
            .field("passthrough_metadata", &self.passthrough_metadata)
            .field(
                "strip_enable_thinking_for_custom_model",
                &self.strip_enable_thinking_for_custom_model,
            )
            .finish_non_exhaustive()
    }
}

#[doc = "Enterprise plugin network policy mode. Defaults to closed."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum ConfigInfoEnterprisePluginNetworkPolicyMode {
    #[serde(rename = "closed")]
    Closed,
    #[serde(rename = "allowlist")]
    Allowlist,
    #[serde(rename = "open")]
    Open,
}

#[doc = "Plugin-specific enterprise network policy."]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::open_properties)]
pub struct ConfigInfoEnterprisePluginNetworkPolicy {
    #[doc = "Enterprise plugin network policy mode. Defaults to closed."]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub mode: Option<ConfigInfoEnterprisePluginNetworkPolicyMode>,
    #[doc = "Hosts allowed for plugin marketplace/install/update network access when mode is allowlist."]
    #[schemars(required)]
    #[serde(
        rename = "allowedHosts",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub allowed_hosts: Option<Vec<String>>,
    #[serde(
        flatten,
        serialize_with = "ConfigInfoEnterprisePluginNetworkPolicy::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigInfoEnterprisePluginNetworkPolicy {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["mode", "allowedHosts"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigInfoEnterprisePluginNetworkPolicy {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigInfoEnterprisePluginNetworkPolicy")
            .field("mode", &self.mode)
            .field("allowed_hosts", &self.allowed_hosts)
            .finish_non_exhaustive()
    }
}

#[doc = "IDaaS authentication configuration overrides. QR code login API endpoints default to production values; use env vars IDAAS_QR_CODE_API_HOST/IDAAS_QR_CODE_API_BASE_PATH for emergency override."]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::open_properties, transform = crate::openapi_support::empty_properties)]
pub struct ConfigInfoEnterpriseIdaas {
    #[serde(
        flatten,
        serialize_with = "ConfigInfoEnterpriseIdaas::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigInfoEnterpriseIdaas {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(fields, &[], serializer)
    }
}
impl ::std::fmt::Debug for ConfigInfoEnterpriseIdaas {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigInfoEnterpriseIdaas")
            .finish_non_exhaustive()
    }
}

#[doc = "Enterprise runtime configuration overrides."]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::open_properties)]
pub struct ConfigInfoEnterprise {
    #[doc = "Enterprise provider identity. Use \"deepseek\", \"gpt\", or \"minimax\" to enable provider-specific OpenAI-compatible behavior."]
    #[schemars(required, extend("minLength" = 1))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub provider: Option<String>,
    #[doc = "Enterprise API protocol. Use \"openai\" for OpenAI-compatible gateways and \"ant\" for Ant-compatible gateways."]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub protocol: Option<ConfigInfoEnterpriseProtocol>,
    #[doc = "When true, the provider is disabled at runtime and hidden from routing. Toggled by provider.disable/enable CRUD operations."]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub disabled: Option<bool>,
    #[doc = "Enterprise API base URL for OpenAI-compatible gateways."]
    #[schemars(required)]
    #[serde(
        rename = "apiBaseUrl",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub api_base_url: Option<String>,
    #[doc = "Enterprise API base URL for Ant-compatible gateways."]
    #[schemars(required)]
    #[serde(
        rename = "anthropicBaseUrl",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub anthropic_base_url: Option<String>,
    #[doc = "Enterprise API key used to authenticate requests."]
    #[schemars(required)]
    #[serde(
        rename = "apiKey",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub api_key: Option<String>,
    #[doc = "Encrypted API key stored via crypto. Takes precedence over apiKey during reading."]
    #[schemars(required)]
    #[serde(
        rename = "encryptedApiKey",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub encrypted_api_key: Option<String>,
    #[doc = "Default enterprise main model identifier."]
    #[schemars(required)]
    #[serde(
        rename = "mainModel",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub main_model: Option<String>,
    #[doc = "Enterprise small/fast model identifier."]
    #[schemars(required)]
    #[serde(
        rename = "smallModel",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub small_model: Option<String>,
    #[doc = "Enterprise deep/reasoning model identifier."]
    #[schemars(required)]
    #[serde(
        rename = "deepModel",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub deep_model: Option<String>,
    #[doc = "Enterprise vision/multimodal model identifier."]
    #[schemars(required)]
    #[serde(
        rename = "vlModel",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub vl_model: Option<String>,
    #[doc = "Provider-scoped logical auto models and route targets."]
    #[schemars(required)]
    #[serde(
        rename = "autoModels",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub auto_models: Option<Vec<ConfigInfoEnterpriseAutoModelsItem>>,
    #[doc = "Sampling temperature for main model requests. Range: 0 to 2. Ignored when thinking is enabled; compatible providers may clamp values above 1."]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("minimum" = 0, "maximum" = 2))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub temperature: Option<f64>,
    #[doc = "Top-p sampling value for providers that support it."]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("minimum" = 0, "maximum" = 1))]
    #[serde(
        rename = "topP",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub top_p: Option<f64>,
    #[doc = "Frequency penalty for providers that support it."]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("minimum" = -2, "maximum" = 2))]
    #[serde(
        rename = "frequencyPenalty",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub frequency_penalty: Option<f64>,
    #[doc = "Presence penalty for providers that support it."]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("minimum" = -2, "maximum" = 2))]
    #[serde(
        rename = "presencePenalty",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub presence_penalty: Option<f64>,
    #[doc = "When false, thinking is disabled. When absent or true, thinking is enabled automatically for supported models."]
    #[schemars(required)]
    #[serde(
        rename = "alwaysThinkingEnabled",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub always_thinking_enabled: Option<bool>,
    #[doc = "When true, subagent thinking is disabled to control output token cost. When absent or false, subagent thinking inherits the parent's thinking config."]
    #[schemars(required)]
    #[serde(
        rename = "disableSubagentThinking",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub disable_subagent_thinking: Option<bool>,
    #[doc = "When true, preserve block-level cache_control metadata when translating Ant requests to OpenAI-compatible enterprise gateways. Leave false/absent for providers that reject unknown content block metadata."]
    #[schemars(required)]
    #[serde(
        rename = "preserveOpenAICompatibleCacheControl",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub preserve_open_ai_compatible_cache_control: Option<bool>,
    #[doc = "Optional model allowlist for preserveOpenAICompatibleCacheControl. Supports exact names and * wildcards, for example [\"qwen3-*\", \"gpt-5.5\"]. When absent, the preserve flag applies to all resolved enterprise models."]
    #[schemars(required, transform = crate::openapi_support::nonempty_strings)]
    #[serde(
        rename = "preserveOpenAICompatibleCacheControlModels",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub preserve_open_ai_compatible_cache_control_models: Option<Vec<String>>,
    #[doc = "Persisted effort level for supported models."]
    #[schemars(required)]
    #[serde(
        rename = "effortLevel",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub effort_level: Option<ConfigInfoEnterpriseEffortLevel>,
    #[doc = "Per-model capabilities keyed by model ID. Overrides default heuristics for contextWindow and maxOutputTokens."]
    #[schemars(required, extend("propertyNames" = {"type":"string","minLength":1}))]
    #[serde(
        rename = "modelCapabilities",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub model_capabilities:
        Option<::std::collections::BTreeMap<String, ConfigInfoEnterpriseModelCapabilitiesValue>>,
    #[doc = "Per-provider custom HTTP headers injected into LLM API requests. Same-name keys override global CODEAGENT3_CUSTOM_HEADERS and enterprise auth headers. Only string values are merged at runtime; non-string values are ignored."]
    #[schemars(required, extend("propertyNames" = {"type":"string"}))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub headers: Option<::std::collections::BTreeMap<String, String>>,
    #[doc = "When true, openaiBody.metadata = antBody.metadata passthrough is executed in the OpenAI fetch adapter. When absent or false, metadata is not forwarded. Default: false."]
    #[schemars(required)]
    #[serde(
        rename = "passthroughMetadata",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub passthrough_metadata: Option<bool>,
    #[doc = "When true and isCustom=true, the OpenAI fetch adapter strips enable_thinking passthrough for the custom model. When absent or false, enable_thinking is forwarded as-is. Default: false."]
    #[schemars(required)]
    #[serde(
        rename = "stripEnableThinkingForCustomModel",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub strip_enable_thinking_for_custom_model: Option<bool>,
    #[doc = "Active enterprise provider config key to use from providers."]
    #[schemars(required, extend("minLength" = 1))]
    #[serde(
        rename = "activeProvider",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub active_provider: Option<String>,
    #[doc = "Active enterprise provider config keys. Models from these providers appear in /model UI. Takes precedence over activeProvider when both are present."]
    #[schemars(required, transform = crate::openapi_support::nonempty_strings)]
    #[serde(
        rename = "activeProviders",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub active_providers: Option<Vec<String>>,
    #[doc = "Named enterprise provider configurations."]
    #[schemars(required, extend("propertyNames" = {"type":"string"}))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub providers: Option<::std::collections::BTreeMap<String, ConfigInfoEnterpriseProvidersValue>>,
    #[doc = "Plugin-specific enterprise network policy."]
    #[schemars(required, transform = crate::openapi_support::open_properties)]
    #[serde(
        rename = "pluginNetworkPolicy",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub plugin_network_policy: Option<ConfigInfoEnterprisePluginNetworkPolicy>,
    #[doc = "IDaaS authentication configuration overrides. QR code login API endpoints default to production values; use env vars IDAAS_QR_CODE_API_HOST/IDAAS_QR_CODE_API_BASE_PATH for emergency override."]
    #[schemars(required, transform = crate::openapi_support::open_properties)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub idaas: Option<ConfigInfoEnterpriseIdaas>,
    #[serde(
        flatten,
        serialize_with = "ConfigInfoEnterprise::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigInfoEnterprise {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &[
                "provider",
                "protocol",
                "disabled",
                "apiBaseUrl",
                "anthropicBaseUrl",
                "apiKey",
                "encryptedApiKey",
                "mainModel",
                "smallModel",
                "deepModel",
                "vlModel",
                "autoModels",
                "temperature",
                "topP",
                "frequencyPenalty",
                "presencePenalty",
                "alwaysThinkingEnabled",
                "disableSubagentThinking",
                "preserveOpenAICompatibleCacheControl",
                "preserveOpenAICompatibleCacheControlModels",
                "effortLevel",
                "modelCapabilities",
                "headers",
                "passthroughMetadata",
                "stripEnableThinkingForCustomModel",
                "activeProvider",
                "activeProviders",
                "providers",
                "pluginNetworkPolicy",
                "idaas",
            ],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigInfoEnterprise {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigInfoEnterprise")
            .field("provider", &self.provider)
            .field("protocol", &self.protocol)
            .field("disabled", &self.disabled)
            .field("api_base_url", &self.api_base_url)
            .field("anthropic_base_url", &self.anthropic_base_url)
            .field("encrypted_api_key", &self.encrypted_api_key)
            .field("main_model", &self.main_model)
            .field("small_model", &self.small_model)
            .field("deep_model", &self.deep_model)
            .field("vl_model", &self.vl_model)
            .field("auto_models", &self.auto_models)
            .field("temperature", &self.temperature)
            .field("top_p", &self.top_p)
            .field("frequency_penalty", &self.frequency_penalty)
            .field("presence_penalty", &self.presence_penalty)
            .field("always_thinking_enabled", &self.always_thinking_enabled)
            .field("disable_subagent_thinking", &self.disable_subagent_thinking)
            .field(
                "preserve_open_ai_compatible_cache_control",
                &self.preserve_open_ai_compatible_cache_control,
            )
            .field(
                "preserve_open_ai_compatible_cache_control_models",
                &self.preserve_open_ai_compatible_cache_control_models,
            )
            .field("effort_level", &self.effort_level)
            .field("model_capabilities", &self.model_capabilities)
            .field("passthrough_metadata", &self.passthrough_metadata)
            .field(
                "strip_enable_thinking_for_custom_model",
                &self.strip_enable_thinking_for_custom_model,
            )
            .field("active_provider", &self.active_provider)
            .field("active_providers", &self.active_providers)
            .field("providers", &self.providers)
            .field("plugin_network_policy", &self.plugin_network_policy)
            .field("idaas", &self.idaas)
            .finish_non_exhaustive()
    }
}
