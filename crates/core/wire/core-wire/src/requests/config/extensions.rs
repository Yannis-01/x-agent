#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchMcpServersValueStdioType {
    #[serde(rename = "stdio")]
    Stdio,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchMcpServersValueStdio {
    #[schemars(required, extend("propertyNames" = {"type":"string"}))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub env: Option<::std::collections::BTreeMap<String, String>>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub args: Option<Vec<String>>,
    pub command: String,
    #[schemars(required)]
    #[serde(
        rename = "type",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub field_type: Option<ConfigPatchMcpServersValueStdioType>,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchMcpServersValueStdio::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchMcpServersValueStdio {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["env", "args", "command", "type"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchMcpServersValueStdio {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchMcpServersValueStdio")
            .field("args", &self.args)
            .field("command", &self.command)
            .field("field_type", &self.field_type)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchMcpServersValueSseType {
    #[serde(rename = "sse")]
    Sse,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchMcpServersValueSse {
    #[schemars(required, extend("propertyNames" = {"type":"string"}))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub headers: Option<::std::collections::BTreeMap<String, String>>,
    pub url: String,
    #[serde(rename = "type")]
    pub field_type: ConfigPatchMcpServersValueSseType,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchMcpServersValueSse::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchMcpServersValueSse {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["headers", "url", "type"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchMcpServersValueSse {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchMcpServersValueSse")
            .field("url", &self.url)
            .field("field_type", &self.field_type)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchMcpServersValueHttpType {
    #[serde(rename = "http")]
    Http,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchMcpServersValueHttp {
    #[schemars(required, extend("propertyNames" = {"type":"string"}))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub headers: Option<::std::collections::BTreeMap<String, String>>,
    pub url: String,
    #[serde(rename = "type")]
    pub field_type: ConfigPatchMcpServersValueHttpType,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchMcpServersValueHttp::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchMcpServersValueHttp {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["headers", "url", "type"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchMcpServersValueHttp {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchMcpServersValueHttp")
            .field("url", &self.url)
            .field("field_type", &self.field_type)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchMcpServersValueSdkType {
    #[serde(rename = "sdk")]
    Sdk,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchMcpServersValueSdk {
    pub name: String,
    #[serde(rename = "type")]
    pub field_type: ConfigPatchMcpServersValueSdkType,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchMcpServersValueSdk::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchMcpServersValueSdk {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["name", "type"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchMcpServersValueSdk {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchMcpServersValueSdk")
            .field("name", &self.name)
            .field("field_type", &self.field_type)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(untagged)]
pub enum ConfigPatchMcpServersValue {
    Stdio(ConfigPatchMcpServersValueStdio),
    Sse(ConfigPatchMcpServersValueSse),
    Http(ConfigPatchMcpServersValueHttp),
    Sdk(ConfigPatchMcpServersValueSdk),
}

#[doc = "Shell interpreter. 'bash' uses your $SHELL (bash/zsh/sh); 'powershell' uses pwsh. Defaults to bash."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum ConfigPatchHooksValueItemHooksItemCommandShell {
    #[serde(rename = "bash")]
    Bash,
    #[serde(rename = "powershell")]
    Powershell,
}

#[doc = "Shell command hook type"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchHooksValueItemHooksItemCommandType {
    #[serde(rename = "command")]
    Command,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchHooksValueItemHooksItemCommand {
    #[doc = "If true, hook runs in background and wakes the model on exit code 2 (blocking error). Implies async."]
    #[schemars(required)]
    #[serde(
        rename = "asyncRewake",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub async_rewake: Option<bool>,
    #[doc = "If true, hook runs in background without blocking"]
    #[schemars(required)]
    #[serde(
        rename = "async",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub field_async: Option<bool>,
    #[doc = "If true, hook runs once and is removed after execution"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub once: Option<bool>,
    #[doc = "Custom status message to display in spinner while hook runs"]
    #[schemars(required)]
    #[serde(
        rename = "statusMessage",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub status_message: Option<String>,
    #[doc = "Timeout in seconds for this specific command"]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("exclusiveMinimum" = 0))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub timeout: Option<f64>,
    #[doc = "Shell interpreter. 'bash' uses your $SHELL (bash/zsh/sh); 'powershell' uses pwsh. Defaults to bash."]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub shell: Option<ConfigPatchHooksValueItemHooksItemCommandShell>,
    #[doc = "PowerShell equivalent command. Used when shell is 'powershell' or when Git Bash is unavailable on Windows and this field is provided (explicit fallback — no implicit bash→powershell conversion). Ignored by older CodeAgentCLI versions (stripped as unknown field)."]
    #[schemars(required)]
    #[serde(
        rename = "commandPowershell",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub command_powershell: Option<String>,
    #[doc = "Permission rule syntax to filter when this hook runs (e.g., \"Bash(git *)\"). Only runs if the tool call matches the pattern. Avoids spawning hooks for non-matching commands."]
    #[schemars(required)]
    #[serde(
        rename = "if",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub field_if: Option<String>,
    #[doc = "Optional unique identifier for deduplication. Hooks with the same non-empty id under the same event and hook type are deduplicated to one (last-wins), regardless of source. Overrides content comparison in isHookEqual."]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub id: Option<String>,
    #[doc = "Shell command to execute"]
    pub command: String,
    #[doc = "Shell command hook type"]
    #[serde(rename = "type")]
    pub field_type: ConfigPatchHooksValueItemHooksItemCommandType,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchHooksValueItemHooksItemCommand::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchHooksValueItemHooksItemCommand {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &[
                "asyncRewake",
                "async",
                "once",
                "statusMessage",
                "timeout",
                "shell",
                "commandPowershell",
                "if",
                "id",
                "command",
                "type",
            ],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchHooksValueItemHooksItemCommand {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchHooksValueItemHooksItemCommand")
            .field("async_rewake", &self.async_rewake)
            .field("field_async", &self.field_async)
            .field("once", &self.once)
            .field("status_message", &self.status_message)
            .field("timeout", &self.timeout)
            .field("shell", &self.shell)
            .field("command_powershell", &self.command_powershell)
            .field("field_if", &self.field_if)
            .field("id", &self.id)
            .field("command", &self.command)
            .field("field_type", &self.field_type)
            .finish_non_exhaustive()
    }
}

#[doc = "LLM prompt hook type"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchHooksValueItemHooksItemPromptType {
    #[serde(rename = "prompt")]
    Prompt,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchHooksValueItemHooksItemPrompt {
    #[doc = "If true, hook runs once and is removed after execution"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub once: Option<bool>,
    #[doc = "Custom status message to display in spinner while hook runs"]
    #[schemars(required)]
    #[serde(
        rename = "statusMessage",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub status_message: Option<String>,
    #[doc = "Model to use for this prompt hook (e.g., \"codeagent-mainmodel-4-6\"). If not specified, uses the default small fast model."]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub model: Option<String>,
    #[doc = "Timeout in seconds for this specific prompt evaluation"]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("exclusiveMinimum" = 0))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub timeout: Option<f64>,
    #[doc = "Permission rule syntax to filter when this hook runs (e.g., \"Bash(git *)\"). Only runs if the tool call matches the pattern. Avoids spawning hooks for non-matching commands."]
    #[schemars(required)]
    #[serde(
        rename = "if",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub field_if: Option<String>,
    #[doc = "Optional unique identifier for deduplication. Hooks with the same non-empty id under the same event and hook type are deduplicated to one (last-wins), regardless of source. Overrides content comparison in isHookEqual."]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub id: Option<String>,
    #[doc = "Prompt to evaluate with LLM. Use $ARGUMENTS placeholder for hook input JSON."]
    pub prompt: String,
    #[doc = "LLM prompt hook type"]
    #[serde(rename = "type")]
    pub field_type: ConfigPatchHooksValueItemHooksItemPromptType,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchHooksValueItemHooksItemPrompt::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchHooksValueItemHooksItemPrompt {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &[
                "once",
                "statusMessage",
                "model",
                "timeout",
                "if",
                "id",
                "prompt",
                "type",
            ],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchHooksValueItemHooksItemPrompt {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchHooksValueItemHooksItemPrompt")
            .field("once", &self.once)
            .field("status_message", &self.status_message)
            .field("model", &self.model)
            .field("timeout", &self.timeout)
            .field("field_if", &self.field_if)
            .field("id", &self.id)
            .field("prompt", &self.prompt)
            .field("field_type", &self.field_type)
            .finish_non_exhaustive()
    }
}

#[doc = "Agentic verifier hook type"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchHooksValueItemHooksItemAgentType {
    #[serde(rename = "agent")]
    Agent,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchHooksValueItemHooksItemAgent {
    #[doc = "If true, hook runs once and is removed after execution"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub once: Option<bool>,
    #[doc = "Custom status message to display in spinner while hook runs"]
    #[schemars(required)]
    #[serde(
        rename = "statusMessage",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub status_message: Option<String>,
    #[doc = "Model to use for this agent hook (e.g., \"codeagent-midmodel-4-6\"). If not specified, uses SmallModel."]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub model: Option<String>,
    #[doc = "Timeout in seconds for agent execution (default 60)"]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("exclusiveMinimum" = 0))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub timeout: Option<f64>,
    #[doc = "Permission rule syntax to filter when this hook runs (e.g., \"Bash(git *)\"). Only runs if the tool call matches the pattern. Avoids spawning hooks for non-matching commands."]
    #[schemars(required)]
    #[serde(
        rename = "if",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub field_if: Option<String>,
    #[doc = "Optional unique identifier for deduplication. Hooks with the same non-empty id under the same event and hook type are deduplicated to one (last-wins), regardless of source. Overrides content comparison in isHookEqual."]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub id: Option<String>,
    #[doc = "Prompt describing what to verify (e.g. \"Verify that unit tests ran and passed.\"). Use $ARGUMENTS placeholder for hook input JSON."]
    pub prompt: String,
    #[doc = "Agentic verifier hook type"]
    #[serde(rename = "type")]
    pub field_type: ConfigPatchHooksValueItemHooksItemAgentType,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchHooksValueItemHooksItemAgent::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchHooksValueItemHooksItemAgent {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &[
                "once",
                "statusMessage",
                "model",
                "timeout",
                "if",
                "id",
                "prompt",
                "type",
            ],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchHooksValueItemHooksItemAgent {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchHooksValueItemHooksItemAgent")
            .field("once", &self.once)
            .field("status_message", &self.status_message)
            .field("model", &self.model)
            .field("timeout", &self.timeout)
            .field("field_if", &self.field_if)
            .field("id", &self.id)
            .field("prompt", &self.prompt)
            .field("field_type", &self.field_type)
            .finish_non_exhaustive()
    }
}

#[doc = "HTTP hook type"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchHooksValueItemHooksItemHttpType {
    #[serde(rename = "http")]
    Http,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchHooksValueItemHooksItemHttp {
    #[doc = "If true, hook runs once and is removed after execution"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub once: Option<bool>,
    #[doc = "Custom status message to display in spinner while hook runs"]
    #[schemars(required)]
    #[serde(
        rename = "statusMessage",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub status_message: Option<String>,
    #[doc = "Explicit list of environment variable names that may be interpolated in header values. Only variables listed here will be resolved; all other $VAR references are left as empty strings. Required for env var interpolation to work."]
    #[schemars(required)]
    #[serde(
        rename = "allowedEnvVars",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub allowed_env_vars: Option<Vec<String>>,
    #[doc = "Additional headers to include in the request. Values may reference environment variables using $VAR_NAME or ${VAR_NAME} syntax (e.g., \"Authorization\": \"Bearer $MY_TOKEN\"). Only variables listed in allowedEnvVars will be interpolated."]
    #[schemars(required, extend("propertyNames" = {"type":"string"}))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub headers: Option<::std::collections::BTreeMap<String, String>>,
    #[doc = "Timeout in seconds for this specific request"]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("exclusiveMinimum" = 0))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub timeout: Option<f64>,
    #[doc = "Permission rule syntax to filter when this hook runs (e.g., \"Bash(git *)\"). Only runs if the tool call matches the pattern. Avoids spawning hooks for non-matching commands."]
    #[schemars(required)]
    #[serde(
        rename = "if",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub field_if: Option<String>,
    #[doc = "Optional unique identifier for deduplication. Hooks with the same non-empty id under the same event and hook type are deduplicated to one (last-wins), regardless of source. Overrides content comparison in isHookEqual."]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub id: Option<String>,
    #[doc = "URL to POST the hook input JSON to"]
    #[schemars(extend("format" = "uri"))]
    pub url: String,
    #[doc = "HTTP hook type"]
    #[serde(rename = "type")]
    pub field_type: ConfigPatchHooksValueItemHooksItemHttpType,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchHooksValueItemHooksItemHttp::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchHooksValueItemHooksItemHttp {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &[
                "once",
                "statusMessage",
                "allowedEnvVars",
                "headers",
                "timeout",
                "if",
                "id",
                "url",
                "type",
            ],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchHooksValueItemHooksItemHttp {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchHooksValueItemHooksItemHttp")
            .field("once", &self.once)
            .field("status_message", &self.status_message)
            .field("allowed_env_vars", &self.allowed_env_vars)
            .field("timeout", &self.timeout)
            .field("field_if", &self.field_if)
            .field("id", &self.id)
            .field("url", &self.url)
            .field("field_type", &self.field_type)
            .finish_non_exhaustive()
    }
}

#[doc = "MCP tool hook type - calls a connected MCP server tool"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchHooksValueItemHooksItemMcpToolType {
    #[serde(rename = "mcp_tool")]
    McpTool,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchHooksValueItemHooksItemMcpTool {
    #[doc = "If true, hook runs once and is removed after execution"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub once: Option<bool>,
    #[doc = "Custom status message to display in spinner while hook runs"]
    #[schemars(required)]
    #[serde(
        rename = "statusMessage",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub status_message: Option<String>,
    #[doc = "Timeout in seconds for this specific MCP tool call"]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("exclusiveMinimum" = 0))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub timeout: Option<f64>,
    #[doc = "Permission rule syntax to filter when this hook runs (e.g., \"Bash(git *)\"). Only runs if the tool call matches the pattern. Avoids spawning hooks for non-matching commands."]
    #[schemars(required)]
    #[serde(
        rename = "if",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub field_if: Option<String>,
    #[doc = "Optional unique identifier for deduplication. Hooks with the same non-empty id under the same event and hook type are deduplicated to one (last-wins), regardless of source. Overrides content comparison in isHookEqual."]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub id: Option<String>,
    #[doc = "Arguments object for the MCP tool. String values support ${path.to.value} substitution from the hook input JSON; nested objects and arrays are substituted recursively."]
    #[schemars(required, extend("propertyNames" = {"type":"string"}), transform = crate::openapi_support::open_properties)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub input: Option<::std::collections::BTreeMap<String, ::serde_json::Value>>,
    #[doc = "Name of the MCP tool to call on the server"]
    pub tool: String,
    #[doc = "Name of the MCP server (must already be connected in the current session)"]
    pub server: String,
    #[doc = "MCP tool hook type - calls a connected MCP server tool"]
    #[serde(rename = "type")]
    pub field_type: ConfigPatchHooksValueItemHooksItemMcpToolType,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchHooksValueItemHooksItemMcpTool::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchHooksValueItemHooksItemMcpTool {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &[
                "once",
                "statusMessage",
                "timeout",
                "if",
                "id",
                "input",
                "tool",
                "server",
                "type",
            ],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchHooksValueItemHooksItemMcpTool {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchHooksValueItemHooksItemMcpTool")
            .field("once", &self.once)
            .field("status_message", &self.status_message)
            .field("timeout", &self.timeout)
            .field("field_if", &self.field_if)
            .field("id", &self.id)
            .field("input", &self.input)
            .field("tool", &self.tool)
            .field("server", &self.server)
            .field("field_type", &self.field_type)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::exclusive_union)]
#[serde(untagged)]
pub enum ConfigPatchHooksValueItemHooksItem {
    Command(ConfigPatchHooksValueItemHooksItemCommand),
    Prompt(ConfigPatchHooksValueItemHooksItemPrompt),
    Agent(ConfigPatchHooksValueItemHooksItemAgent),
    Http(ConfigPatchHooksValueItemHooksItemHttp),
    McpTool(ConfigPatchHooksValueItemHooksItemMcpTool),
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchHooksValueItem {
    #[doc = "List of hooks to execute when the matcher matches"]
    pub hooks: Vec<ConfigPatchHooksValueItemHooksItem>,
    #[doc = "String pattern to match (e.g. tool names like \"Write\")"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub matcher: Option<String>,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchHooksValueItem::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchHooksValueItem {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["hooks", "matcher"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchHooksValueItem {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchHooksValueItem")
            .field("hooks", &self.hooks)
            .field("matcher", &self.matcher)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(untagged)]
pub enum ConfigPatchEnabledPluginsValue {
    Variant1(Vec<String>),
    Variant2(bool),
    #[schemars(transform = crate::openapi_support::object_schema)]
    Variant3(::serde_json::Value),
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(untagged)]
pub enum ConfigPatchPluginConfigsValueMcpServersValueValue {
    Variant1(String),
    #[schemars(transform = crate::openapi_support::without_number_format)]
    Variant2(::serde_json::Number),
    Variant3(bool),
    Variant4(Vec<String>),
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(untagged)]
pub enum ConfigPatchPluginConfigsValueOptionsValue {
    Variant1(String),
    #[schemars(transform = crate::openapi_support::without_number_format)]
    Variant2(::serde_json::Number),
    Variant3(bool),
    Variant4(Vec<String>),
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchPluginConfigsValue {
    #[doc = "User configuration values for MCP servers keyed by server name"]
    #[schemars(required, transform = crate::openapi_support::string_map_values, extend("propertyNames" = {"type":"string"}))]
    #[serde(
        rename = "mcpServers",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub mcp_servers: Option<
        ::std::collections::BTreeMap<
            String,
            ::std::collections::BTreeMap<String, ConfigPatchPluginConfigsValueMcpServersValueValue>,
        >,
    >,
    #[doc = "Non-sensitive option values from plugin manifest userConfig, keyed by option name. Sensitive values go to secure storage instead."]
    #[schemars(required, extend("propertyNames" = {"type":"string"}))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub options:
        Option<::std::collections::BTreeMap<String, ConfigPatchPluginConfigsValueOptionsValue>>,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchPluginConfigsValue::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchPluginConfigsValue {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["mcpServers", "options"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchPluginConfigsValue {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchPluginConfigsValue")
            .field("mcp_servers", &self.mcp_servers)
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(untagged)]
pub enum ConfigPatchPluginItem {
    Variant1(String),
    #[schemars(extend("items" = {"not":{}}), transform = crate::openapi_support::plugin_options_tuple)]
    Variant2(
        (
            String,
            ::std::collections::BTreeMap<String, ::serde_json::Value>,
        ),
    ),
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(untagged)]
pub enum ConfigPatchPluginOriginsItemSpec {
    Variant1(String),
    #[schemars(extend("items" = {"not":{}}), transform = crate::openapi_support::plugin_options_tuple)]
    Variant2(
        (
            String,
            ::std::collections::BTreeMap<String, ::serde_json::Value>,
        ),
    ),
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum ConfigPatchPluginOriginsItemScope {
    #[serde(rename = "global")]
    Global,
    #[serde(rename = "local")]
    Local,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchPluginOriginsItem {
    pub spec: ConfigPatchPluginOriginsItemSpec,
    pub source: String,
    pub scope: ConfigPatchPluginOriginsItemScope,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchPluginOriginsItem::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchPluginOriginsItem {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["spec", "source", "scope"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchPluginOriginsItem {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchPluginOriginsItem")
            .field("spec", &self.spec)
            .field("source", &self.source)
            .field("scope", &self.scope)
            .finish_non_exhaustive()
    }
}

#[doc = "Skills paths and URLs"]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchSkills {
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub paths: Option<Vec<String>>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub urls: Option<Vec<String>>,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchSkills::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchSkills {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["paths", "urls"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchSkills {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchSkills")
            .field("paths", &self.paths)
            .field("urls", &self.urls)
            .finish_non_exhaustive()
    }
}
