#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigInfoMcpServersValueStdioType {
    #[serde(rename = "stdio")]
    Stdio,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoMcpServersValueStdio {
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
    pub field_type: Option<ConfigInfoMcpServersValueStdioType>,
}
impl ::std::fmt::Debug for ConfigInfoMcpServersValueStdio {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigInfoMcpServersValueStdio")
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
pub enum ConfigInfoMcpServersValueSseType {
    #[serde(rename = "sse")]
    Sse,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoMcpServersValueSse {
    #[schemars(required, extend("propertyNames" = {"type":"string"}))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub headers: Option<::std::collections::BTreeMap<String, String>>,
    pub url: String,
    #[serde(rename = "type")]
    pub field_type: ConfigInfoMcpServersValueSseType,
}
impl ::std::fmt::Debug for ConfigInfoMcpServersValueSse {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigInfoMcpServersValueSse")
            .field("url", &self.url)
            .field("field_type", &self.field_type)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigInfoMcpServersValueHttpType {
    #[serde(rename = "http")]
    Http,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoMcpServersValueHttp {
    #[schemars(required, extend("propertyNames" = {"type":"string"}))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub headers: Option<::std::collections::BTreeMap<String, String>>,
    pub url: String,
    #[serde(rename = "type")]
    pub field_type: ConfigInfoMcpServersValueHttpType,
}
impl ::std::fmt::Debug for ConfigInfoMcpServersValueHttp {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigInfoMcpServersValueHttp")
            .field("url", &self.url)
            .field("field_type", &self.field_type)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigInfoMcpServersValueSdkType {
    #[serde(rename = "sdk")]
    Sdk,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoMcpServersValueSdk {
    pub name: String,
    #[serde(rename = "type")]
    pub field_type: ConfigInfoMcpServersValueSdkType,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(untagged)]
pub enum ConfigInfoMcpServersValue {
    Stdio(ConfigInfoMcpServersValueStdio),
    Sse(ConfigInfoMcpServersValueSse),
    Http(ConfigInfoMcpServersValueHttp),
    Sdk(ConfigInfoMcpServersValueSdk),
}

#[doc = "Shell interpreter. 'bash' uses your $SHELL (bash/zsh/sh); 'powershell' uses pwsh. Defaults to bash."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum ConfigInfoHooksValueItemHooksItemCommandShell {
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
pub enum ConfigInfoHooksValueItemHooksItemCommandType {
    #[serde(rename = "command")]
    Command,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoHooksValueItemHooksItemCommand {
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
    pub shell: Option<ConfigInfoHooksValueItemHooksItemCommandShell>,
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
    pub field_type: ConfigInfoHooksValueItemHooksItemCommandType,
}

#[doc = "LLM prompt hook type"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigInfoHooksValueItemHooksItemPromptType {
    #[serde(rename = "prompt")]
    Prompt,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoHooksValueItemHooksItemPrompt {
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
    pub field_type: ConfigInfoHooksValueItemHooksItemPromptType,
}

#[doc = "Agentic verifier hook type"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigInfoHooksValueItemHooksItemAgentType {
    #[serde(rename = "agent")]
    Agent,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoHooksValueItemHooksItemAgent {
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
    pub field_type: ConfigInfoHooksValueItemHooksItemAgentType,
}

#[doc = "HTTP hook type"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigInfoHooksValueItemHooksItemHttpType {
    #[serde(rename = "http")]
    Http,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoHooksValueItemHooksItemHttp {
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
    pub field_type: ConfigInfoHooksValueItemHooksItemHttpType,
}
impl ::std::fmt::Debug for ConfigInfoHooksValueItemHooksItemHttp {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigInfoHooksValueItemHooksItemHttp")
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
pub enum ConfigInfoHooksValueItemHooksItemMcpToolType {
    #[serde(rename = "mcp_tool")]
    McpTool,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoHooksValueItemHooksItemMcpTool {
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
    pub field_type: ConfigInfoHooksValueItemHooksItemMcpToolType,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::exclusive_union)]
#[serde(untagged)]
pub enum ConfigInfoHooksValueItemHooksItem {
    Command(ConfigInfoHooksValueItemHooksItemCommand),
    Prompt(ConfigInfoHooksValueItemHooksItemPrompt),
    Agent(ConfigInfoHooksValueItemHooksItemAgent),
    Http(ConfigInfoHooksValueItemHooksItemHttp),
    McpTool(ConfigInfoHooksValueItemHooksItemMcpTool),
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoHooksValueItem {
    #[doc = "List of hooks to execute when the matcher matches"]
    pub hooks: Vec<ConfigInfoHooksValueItemHooksItem>,
    #[doc = "String pattern to match (e.g. tool names like \"Write\")"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub matcher: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(untagged)]
pub enum ConfigInfoEnabledPluginsValue {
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
pub enum ConfigInfoPluginConfigsValueMcpServersValueValue {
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
pub enum ConfigInfoPluginConfigsValueOptionsValue {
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
#[serde(deny_unknown_fields)]
pub struct ConfigInfoPluginConfigsValue {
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
            ::std::collections::BTreeMap<String, ConfigInfoPluginConfigsValueMcpServersValueValue>,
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
        Option<::std::collections::BTreeMap<String, ConfigInfoPluginConfigsValueOptionsValue>>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(untagged)]
pub enum ConfigInfoPluginItem {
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
pub enum ConfigInfoPluginOriginsItemSpec {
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
pub enum ConfigInfoPluginOriginsItemScope {
    #[serde(rename = "global")]
    Global,
    #[serde(rename = "local")]
    Local,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoPluginOriginsItem {
    pub spec: ConfigInfoPluginOriginsItemSpec,
    pub source: String,
    pub scope: ConfigInfoPluginOriginsItemScope,
}

#[doc = "Skills paths and URLs"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoSkills {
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
}
