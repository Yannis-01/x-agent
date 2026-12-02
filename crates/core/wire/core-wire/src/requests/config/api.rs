#[doc = "ConfigPatchSchema"]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema", "additionalProperties" = {}))]
pub struct ConfigPatch {
    #[doc = "JSON Schema reference for CodeAgent settings"]
    #[schemars(required, extend("const" = ""))]
    #[serde(
        rename = "$schema",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub schema: Option<String>,
    #[doc = "Path to a script that outputs authentication values"]
    #[schemars(required)]
    #[serde(
        rename = "apiKeyHelper",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub api_key_helper: Option<String>,
    #[doc = "Path to a script that exports AWS credentials"]
    #[schemars(required)]
    #[serde(
        rename = "awsCredentialExport",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub aws_credential_export: Option<String>,
    #[doc = "Path to a script that refreshes AWS authentication"]
    #[schemars(required)]
    #[serde(
        rename = "awsAuthRefresh",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub aws_auth_refresh: Option<String>,
    #[doc = "Types to refresh GCP authentication (e.g., gcloud auth application-default login)"]
    #[schemars(required)]
    #[serde(
        rename = "gcpAuthRefresh",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub gcp_auth_refresh: Option<String>,
    #[doc = "Custom file suggestion configuration for @ mentions"]
    #[schemars(required)]
    #[serde(
        rename = "fileSuggestion",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub file_suggestion: Option<ConfigPatchFileSuggestion>,
    #[doc = "Built-in file suggestion search configuration"]
    #[schemars(required)]
    #[serde(
        rename = "fileSuggestionSearch",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub file_suggestion_search: Option<ConfigPatchFileSuggestionSearch>,
    #[doc = "Whether file picker should respect .gitignore files (default: true). Note: .ignore files are always respected."]
    #[schemars(required)]
    #[serde(
        rename = "respectGitignore",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub respect_gitignore: Option<bool>,
    #[doc = "Number of days to retain chat transcripts (default: 30). Setting to 0 disables session persistence entirely: no transcripts are written and existing transcripts are deleted at startup."]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("minimum" = 0, "maximum" = 9007199254740991_i64))]
    #[serde(
        rename = "cleanupPeriodDays",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub cleanup_period_days: Option<i64>,
    #[doc = "Environment variables to set for CodeAgent sessions"]
    #[schemars(required, extend("propertyNames" = {"type":"string"}))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub env: Option<::std::collections::BTreeMap<String, String>>,
    #[doc = "MCP servers configured in settings.json"]
    #[schemars(required, extend("propertyNames" = {"type":"string"}))]
    #[serde(
        rename = "mcpServers",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub mcp_servers: Option<::std::collections::BTreeMap<String, ConfigPatchMcpServersValue>>,
    #[doc = "Customize attribution text for commits and PRs. Each field defaults to the standard CodeAgent attribution if not set."]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub attribution: Option<ConfigPatchAttribution>,
    #[doc = "Deprecated: Use attribution instead. Whether to include co-authored-by attribution in commits and PRs (defaults to true)"]
    #[schemars(required)]
    #[serde(
        rename = "includeCoAuthoredBy",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub include_co_authored_by: Option<bool>,
    #[doc = "Include built-in commit and PR workflow instructions in the system prompt (default: true)"]
    #[schemars(required)]
    #[serde(
        rename = "includeGitInstructions",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub include_git_instructions: Option<bool>,
    #[doc = "Tool usage permissions configuration"]
    #[schemars(required, transform = crate::openapi_support::open_properties)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub permissions: Option<ConfigPatchPermissions>,
    #[doc = "Permission approval wait timeout in milliseconds. Undefined/0: never timeout (align with develop-green — permission requires user confirmation). >0: use user value (recommended minimum: 180000 / 3 minutes). <0: never timeout (waiter only resolved by reply/abort)."]
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        rename = "permissionWaitTimeoutMs",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub permission_wait_timeout_ms: Option<f64>,
    #[doc = "Override the default model used by CodeAgent"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub model: Option<String>,
    #[doc = "Provider key for model ID isolation (e.g. \"zhipu\", \"openai\"). When set, routing uses (provider, model) pair instead of model ID alone."]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub provider: Option<String>,
    #[doc = "Enterprise runtime configuration overrides."]
    #[schemars(required, transform = crate::openapi_support::open_properties)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub enterprise: Option<ConfigPatchEnterprise>,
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
    #[doc = "Allowlist of models that users can select. Accepts family aliases (\"deepModel\" allows any deepModel version), version prefixes (\"deepmodel-4-5\" allows only that version), and full model IDs. If undefined, all models are available. If empty array, only the default model is available. Typically set in managed settings by enterprise administrators."]
    #[schemars(required)]
    #[serde(
        rename = "availableModels",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub available_models: Option<Vec<String>>,
    #[doc = "Override mapping from CodeAgent model ID (e.g. \"codeagent-deepmodel-4-6\") to provider-specific model ID (e.g. a Bedrock inference profile ARN). Typically set in managed settings by enterprise administrators."]
    #[schemars(required, extend("propertyNames" = {"type":"string"}))]
    #[serde(
        rename = "modelOverrides",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub model_overrides: Option<::std::collections::BTreeMap<String, String>>,
    #[doc = "Whether to automatically approve all MCP servers in the project"]
    #[schemars(required)]
    #[serde(
        rename = "enableAllProjectMcpServers",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub enable_all_project_mcp_servers: Option<bool>,
    #[doc = "Maximum length for final MCP tool names (mcp__server__tool). Positive integers enable validation; unset, -1, or invalid values disable validation at runtime."]
    #[schemars(required)]
    #[serde(
        rename = "mcpToolNameMaxLength",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub mcp_tool_name_max_length: Option<::serde_json::Value>,
    #[doc = "List of approved MCP servers from .mcp.json"]
    #[schemars(required)]
    #[serde(
        rename = "enabledMcpjsonServers",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub enabled_mcpjson_servers: Option<Vec<String>>,
    #[doc = "List of rejected MCP servers from .mcp.json"]
    #[schemars(required)]
    #[serde(
        rename = "disabledMcpjsonServers",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub disabled_mcpjson_servers: Option<Vec<String>>,
    #[doc = "Enterprise-permitted MCP server allowlist. Spans every scope, including enterprise entries from managed-mcp.json. Omitted → unrestricted; empty array → fully locked down. On conflict the denylist wins."]
    #[schemars(required)]
    #[serde(
        rename = "allowedMcpServers",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub allowed_mcp_servers: Option<Vec<ConfigPatchAllowedMcpServersItem>>,
    #[doc = "Enterprise-blocked MCP server denylist. A blocked server is refused in every scope, enterprise included. Whenever a server appears on both lists, the denylist prevails."]
    #[schemars(required)]
    #[serde(
        rename = "deniedMcpServers",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub denied_mcp_servers: Option<Vec<ConfigPatchDeniedMcpServersItem>>,
    #[doc = "Custom commands to run before/after tool executions"]
    #[schemars(required, extend("propertyNames" = {"type":"string","enum":["PreToolUse","PostToolUse","PostToolUseFailure","Notification","UserPromptSubmit","SessionStart","SessionEnd","Stop","StopFailure","SubagentStart","SubagentStop","PreCompact","PostCompact","PermissionRequest","PermissionDenied","Setup","TeammateIdle","TaskCreated","TaskCompleted","Elicitation","ElicitationResult","ConfigChange","WorktreeCreate","WorktreeRemove","InstructionsLoaded","CwdChanged","FileChanged","PreShellExecute","PostShellExecute","SessionCompacting","SessionCompactionAutocontinue","CommandExecuteBefore","SystemPromptTransform","ChatMessage","ChatParams","ChatHeaders","ToolDefinitionTransform","ExperimentalChatMessagesTransform","ExperimentalTextComplete","PostRewind","MessageDisplay"]}))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub hooks: Option<::std::collections::BTreeMap<String, Vec<ConfigPatchHooksValueItem>>>,
    #[doc = "Git worktree configuration for --worktree flag."]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub worktree: Option<ConfigPatchWorktree>,
    #[doc = "Disable all hooks and statusLine execution"]
    #[schemars(required)]
    #[serde(
        rename = "disableAllHooks",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub disable_all_hooks: Option<bool>,
    #[doc = "WinPet desktop companion integration."]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub winpet: Option<ConfigPatchWinpet>,
    #[doc = "Default shell for input-box ! commands. Defaults to 'bash' on all platforms (no Windows auto-flip)."]
    #[schemars(required)]
    #[serde(
        rename = "defaultShell",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub default_shell: Option<ConfigPatchDefaultShell>,
    #[doc = "When true (and set in managed settings), only hooks from managed settings run. User, project, and local hooks are ignored."]
    #[schemars(required)]
    #[serde(
        rename = "allowManagedHooksOnly",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub allow_managed_hooks_only: Option<bool>,
    #[doc = "Allow inline shell commands (!`...` / ```!...```) in skills and plugins. SECURITY WARNING: Skills/plugins from marketplace can contain malicious commands. Only enable if you trust all skill/plugin sources. Default: false."]
    #[schemars(required)]
    #[serde(
        rename = "allowInlineShellCommandsInSkills",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub allow_inline_shell_commands_in_skills: Option<bool>,
    #[doc = "Allowlist of URL patterns that HTTP hooks may target. Supports * as a wildcard (e.g. \"https://hooks.example.com/*\"). When set, HTTP hooks with non-matching URLs are blocked. If undefined, all URLs are allowed. If empty array, no HTTP hooks are allowed. Arrays merge across settings sources (same semantics as allowedMcpServers)."]
    #[schemars(required)]
    #[serde(
        rename = "allowedHttpHookUrls",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub allowed_http_hook_urls: Option<Vec<String>>,
    #[doc = "Allowlist of environment variable names HTTP hooks may interpolate into headers. When set, each hook's effective allowedEnvVars is the intersection with this list. If undefined, no restriction is applied. Arrays merge across settings sources (same semantics as allowedMcpServers)."]
    #[schemars(required)]
    #[serde(
        rename = "httpHookAllowedEnvVars",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub http_hook_allowed_env_vars: Option<Vec<String>>,
    #[doc = "When true (and set in managed settings), only permission rules (allow/deny/ask) from managed settings are respected. User, project, local, and CLI argument permission rules are ignored."]
    #[schemars(required)]
    #[serde(
        rename = "allowManagedPermissionRulesOnly",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub allow_managed_permission_rules_only: Option<bool>,
    #[doc = "When true (and set in managed settings), allowedMcpServers is only read from managed settings. deniedMcpServers still merges from all sources, so users can deny servers for themselves. Users can still add their own MCP servers, but only the admin-defined allowlist applies."]
    #[schemars(required)]
    #[serde(
        rename = "allowManagedMcpServersOnly",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub allow_managed_mcp_servers_only: Option<bool>,
    #[doc = "When set in managed settings, blocks non-plugin customization sources for the listed surfaces. Array form locks specific surfaces (e.g. [\"skills\", \"hooks\"]); `true` locks all four; `false` is an explicit no-op. Blocked: ~/.cac/{surface}/, .cac/{surface}/ (project), settings.json hooks, .mcp.json. NOT blocked: plugin-provided customizations. Composes with strictKnownMarketplaces for end-to-end admin control — plugins gated by marketplace allowlist, everything else blocked here."]
    #[schemars(required)]
    #[serde(
        rename = "strictPluginOnlyCustomization",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub strict_plugin_only_customization: Option<ConfigPatchStrictPluginOnlyCustomization>,
    #[doc = "Custom status line display configuration"]
    #[schemars(required)]
    #[serde(
        rename = "statusLine",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub status_line: Option<ConfigPatchStatusLine>,
    #[doc = "Enabled plugins using plugin-id@marketplace-id format. Example: { \"formatter@ai-tools\": true }. Also supports extended format with version constraints."]
    #[schemars(required, extend("propertyNames" = {"type":"string"}))]
    #[serde(
        rename = "enabledPlugins",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub enabled_plugins:
        Option<::std::collections::BTreeMap<String, ConfigPatchEnabledPluginsValue>>,
    #[doc = "Additional marketplaces to make available for this repository. Typically used in repository .cac/settings.json to ensure team members have required plugin sources."]
    #[schemars(required, extend("propertyNames" = {"type":"string"}))]
    #[serde(
        rename = "extraKnownMarketplaces",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub extra_known_marketplaces:
        Option<::std::collections::BTreeMap<String, ConfigPatchExtraKnownMarketplacesValue>>,
    #[doc = "Enterprise strict list of allowed marketplace sources. When set in managed settings, ONLY these exact sources can be added as marketplaces. The check happens BEFORE downloading, so blocked sources never touch the filesystem. Note: this is a policy gate only — it does NOT register marketplaces. To pre-register allowed marketplaces for users, also set extraKnownMarketplaces."]
    #[schemars(required)]
    #[serde(
        rename = "strictKnownMarketplaces",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub strict_known_marketplaces: Option<Vec<ConfigPatchStrictKnownMarketplacesItem>>,
    #[doc = "Enterprise blocklist of marketplace sources. When set in managed settings, these exact sources are blocked from being added as marketplaces. The check happens BEFORE downloading, so blocked sources never touch the filesystem."]
    #[schemars(required)]
    #[serde(
        rename = "blockedMarketplaces",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub blocked_marketplaces: Option<Vec<ConfigPatchBlockedMarketplacesItem>>,
    #[doc = "Force a specific login method: \"codeagentai\" for CodeAgent Pro/Max, \"console\" for Console billing"]
    #[schemars(required)]
    #[serde(
        rename = "forceLoginMethod",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub force_login_method: Option<ConfigPatchForceLoginMethod>,
    #[doc = "Organization UUID to use for OAuth login"]
    #[schemars(required)]
    #[serde(
        rename = "forceLoginOrgUUID",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub force_login_org_uuid: Option<String>,
    #[doc = "Path to a script that outputs OpenTelemetry headers"]
    #[schemars(required)]
    #[serde(
        rename = "otelHeadersHelper",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub otel_headers_helper: Option<String>,
    #[doc = "Controls the output style for assistant responses"]
    #[schemars(required)]
    #[serde(
        rename = "outputStyle",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub output_style: Option<String>,
    #[doc = "Preferred language for responses and voice dictation (e.g., \"japanese\", \"spanish\")"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub language: Option<String>,
    #[doc = "Skip the WebFetch blocklist check for enterprise environments with restrictive security policies"]
    #[schemars(required)]
    #[serde(
        rename = "skipWebFetchPreflight",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub skip_web_fetch_preflight: Option<bool>,
    #[doc = "Emit sdk.message SSE events for headless/programmatic consumers. Default: false. When disabled, sdk.message events are not emitted, reducing SSE traffic and backlog pressure. Headless CLI mode (-p) enables this automatically."]
    #[schemars(required)]
    #[serde(
        rename = "emitSdkMessage",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub emit_sdk_message: Option<bool>,
    #[schemars(required, transform = crate::openapi_support::open_properties)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub sandbox: Option<ConfigPatchSandbox>,
    #[doc = "Whether the default security configuration has been applied during installation"]
    #[schemars(required)]
    #[serde(
        rename = "securityConfigured",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub security_configured: Option<bool>,
    #[doc = "Sensitive file patterns to protect. Files matching these patterns outside the working directory are restricted."]
    #[schemars(required)]
    #[serde(
        rename = "sensitiveFilePatterns",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub sensitive_file_patterns: Option<ConfigPatchSensitiveFilePatterns>,
    #[doc = "Behavior when reading sensitive files outside the working directory. \"deny\" blocks access, \"ask\" prompts the user, \"allow\" permits access. Defaults to \"deny\"."]
    #[schemars(required)]
    #[serde(
        rename = "sensitiveFileOutsideCwdBehavior",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub sensitive_file_outside_cwd_behavior: Option<ConfigPatchSensitiveFileOutsideCwdBehavior>,
    #[doc = "Probability (0–1) that the session quality survey appears when eligible. 0.05 is a reasonable starting point."]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("minimum" = 0, "maximum" = 1))]
    #[serde(
        rename = "feedbackSurveyRate",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub feedback_survey_rate: Option<f64>,
    #[doc = "Enable skill resident cache: non-resident skills are hidden from the skill listing but remain callable via the Skill tool after a skill_search lookup. Set to false to inject all skills into the listing (legacy behavior)."]
    #[schemars(required)]
    #[serde(
        rename = "skillResidentCacheEnabled",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub skill_resident_cache_enabled: Option<bool>,
    #[doc = "Enable the skill_search tool. When false, the tool is not registered, so the model cannot search hidden skills; all skills are then injected into the skill listing (same effect as skillResidentCacheEnabled=false). Use this as a fallback when skill_search misses a skill you need. Default: true."]
    #[schemars(required)]
    #[serde(
        rename = "skillSearchEnabled",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub skill_search_enabled: Option<bool>,
    #[doc = "Skill names that must always stay resident in the skill listing, so they are visible without a skill_search lookup. Supports exact names and prefix wildcards (e.g. \"codecheck:*\" matches every skill of the codecheck plugin). Pinned skills bypass the score/quantity/budget limits of the resident cache."]
    #[schemars(required)]
    #[serde(
        rename = "alwaysResidentSkills",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub always_resident_skills: Option<Vec<String>>,
    #[doc = "Whether to show tips in the spinner"]
    #[schemars(required)]
    #[serde(
        rename = "spinnerTipsEnabled",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub spinner_tips_enabled: Option<bool>,
    #[doc = "Customize spinner verbs. mode: \"append\" adds verbs to defaults, \"replace\" uses only your verbs."]
    #[schemars(required)]
    #[serde(
        rename = "spinnerVerbs",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub spinner_verbs: Option<ConfigPatchSpinnerVerbs>,
    #[doc = "Override spinner tips. tips: array of tip strings. excludeDefault: if true, only show custom tips (default: false)."]
    #[schemars(required)]
    #[serde(
        rename = "spinnerTipsOverride",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub spinner_tips_override: Option<ConfigPatchSpinnerTipsOverride>,
    #[doc = "Whether to disable syntax highlighting in diffs"]
    #[schemars(required)]
    #[serde(
        rename = "syntaxHighlightingDisabled",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub syntax_highlighting_disabled: Option<bool>,
    #[doc = "Whether /rename updates the terminal tab title (defaults to true). Set to false to keep auto-generated topic titles."]
    #[schemars(required)]
    #[serde(
        rename = "terminalTitleFromRename",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub terminal_title_from_rename: Option<bool>,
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
    #[doc = "Persisted effort level for supported models."]
    #[schemars(required)]
    #[serde(
        rename = "effortLevel",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub effort_level: Option<ConfigPatchEffortLevel>,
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
    #[doc = "Advisor model for the server-side advisor tool."]
    #[schemars(required)]
    #[serde(
        rename = "advisorModel",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub advisor_model: Option<String>,
    #[doc = "When true, fast mode is enabled. When absent or false, fast mode is off."]
    #[schemars(required)]
    #[serde(
        rename = "fastMode",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub fast_mode: Option<bool>,
    #[doc = "When true, fast mode does not persist across sessions. Each session starts with fast mode off."]
    #[schemars(required)]
    #[serde(
        rename = "fastModePerSessionOptIn",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub fast_mode_per_session_opt_in: Option<bool>,
    #[doc = "When false, prompt suggestions are disabled. When absent or true, prompt suggestions are enabled."]
    #[schemars(required)]
    #[serde(
        rename = "promptSuggestionEnabled",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub prompt_suggestion_enabled: Option<bool>,
    #[doc = "When true, the plan-approval dialog offers a \"clear context\" option. Defaults to false."]
    #[schemars(required)]
    #[serde(
        rename = "showClearContextOnPlanAccept",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub show_clear_context_on_plan_accept: Option<bool>,
    #[doc = "Agent definitions keyed by agent name"]
    #[schemars(required, extend("propertyNames" = {"type":"string"}))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub agent: Option<::std::collections::BTreeMap<String, ConfigPatchAgentValue>>,
    #[doc = "Company announcements to display at startup (one will be randomly selected if multiple are provided)"]
    #[schemars(required)]
    #[serde(
        rename = "companyAnnouncements",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub company_announcements: Option<Vec<String>>,
    #[doc = "Per-plugin configuration including MCP server user configs, keyed by plugin ID (plugin@marketplace format)"]
    #[schemars(required, extend("propertyNames" = {"type":"string"}))]
    #[serde(
        rename = "pluginConfigs",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub plugin_configs: Option<::std::collections::BTreeMap<String, ConfigPatchPluginConfigsValue>>,
    #[doc = "Remote session configuration"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub remote: Option<ConfigPatchRemote>,
    #[doc = "Release channel for auto-updates (latest or stable)"]
    #[schemars(required)]
    #[serde(
        rename = "autoUpdatesChannel",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub auto_updates_channel: Option<ConfigPatchAutoUpdatesChannel>,
    #[doc = "Prevent codeagentcli:// protocol handler registration with the OS"]
    #[schemars(required)]
    #[serde(
        rename = "disableDeepLinkRegistration",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub disable_deep_link_registration: Option<ConfigPatchDisableDeepLinkRegistration>,
    #[doc = "Minimum version to stay on - prevents downgrades when switching to stable channel"]
    #[schemars(required)]
    #[serde(
        rename = "minimumVersion",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub minimum_version: Option<String>,
    #[doc = "Custom directory for plan files, relative to project root. If not set, defaults to ~/.cac/plans/"]
    #[schemars(required)]
    #[serde(
        rename = "plansDirectory",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub plans_directory: Option<String>,
    #[doc = "Teams/Enterprise opt-in for channel notifications (MCP servers with the codeagent/channel capability pushing inbound messages). Default off. Set true to allow; users then select servers via --channels."]
    #[schemars(required)]
    #[serde(
        rename = "channelsEnabled",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub channels_enabled: Option<bool>,
    #[doc = "Teams/Enterprise allowlist of channel plugins. When set, replaces the default CodeAgent allowlist — admins decide which plugins may push inbound messages. Undefined falls back to the default. Requires channelsEnabled: true."]
    #[schemars(required)]
    #[serde(
        rename = "allowedChannelPlugins",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub allowed_channel_plugins: Option<Vec<ConfigPatchAllowedChannelPluginsItem>>,
    #[doc = "Reduce or disable animations for accessibility (spinner shimmer, flash effects, etc.)"]
    #[schemars(required)]
    #[serde(
        rename = "prefersReducedMotion",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub prefers_reduced_motion: Option<bool>,
    #[doc = "Enable auto-memory for this project. When disabled, the auto-memory directory will not be read from or written to."]
    #[schemars(required)]
    #[serde(
        rename = "autoMemoryEnabled",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub auto_memory_enabled: Option<bool>,
    #[doc = "Memory extraction frequency in turns. Used when adaptiveGateEnabled is false (fixed N-round mode). Default: 15."]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("minimum" = 1, "maximum" = 9007199254740991_i64))]
    #[serde(
        rename = "memoryExtractInterval",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub memory_extract_interval: Option<i64>,
    #[doc = "Custom directory path for auto-memory storage. Supports ~/ prefix for home directory expansion. Ignored if set in projectSettings (checked-in .cac/settings.json) for security. When unset, defaults to ~/.cac/projects/<sanitized-cwd>/memory/."]
    #[schemars(required)]
    #[serde(
        rename = "autoMemoryDirectory",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub auto_memory_directory: Option<String>,
    #[doc = "Enable experience extraction and retrieval for this project. When enabled, engineering experiences are automatically extracted from conversations and relevant past experiences are injected into context. Defaults to true."]
    #[schemars(required)]
    #[serde(
        rename = "experienceEnabled",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub experience_enabled: Option<bool>,
    #[doc = "Memory eviction configuration for auto-memory."]
    #[schemars(required)]
    #[serde(
        rename = "autoMemoryEviction",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub auto_memory_eviction: Option<ConfigPatchAutoMemoryEviction>,
    #[doc = "Adaptive memory extraction gate configuration."]
    #[schemars(required)]
    #[serde(
        rename = "autoMemoryGate",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub auto_memory_gate: Option<ConfigPatchAutoMemoryGate>,
    #[doc = "Control automatic component checking and installation. true=check all, false=skip all, or specify per-type overrides."]
    #[schemars(required)]
    #[serde(
        rename = "componentCheck",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub component_check: Option<ConfigPatchComponentCheck>,
    #[doc = "Enable background memory consolidation (auto-dream). When set, overrides the server-side default."]
    #[schemars(required)]
    #[serde(
        rename = "autoDreamEnabled",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub auto_dream_enabled: Option<bool>,
    #[doc = "Show thinking summaries in the transcript view (ctrl+o). Default: false."]
    #[schemars(required)]
    #[serde(
        rename = "showThinkingSummaries",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub show_thinking_summaries: Option<bool>,
    #[doc = "Whether the user has accepted the bypass permissions mode dialog"]
    #[schemars(required)]
    #[serde(
        rename = "skipDangerousModePermissionPrompt",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub skip_dangerous_mode_permission_prompt: Option<bool>,
    #[doc = "Auto mode classifier prompt customization"]
    #[schemars(required)]
    #[serde(
        rename = "autoMode",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub auto_mode: Option<ConfigPatchAutoMode>,
    #[doc = "SSH connection configurations for remote environments. Typically set in managed settings by enterprise administrators to pre-configure SSH connections for team members."]
    #[schemars(required)]
    #[serde(
        rename = "sshConfigs",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub ssh_configs: Option<Vec<ConfigPatchSshConfigsItem>>,
    #[doc = "Glob patterns or absolute paths of instruction files to exclude from loading, including AGENTS.md, AGENTS.local.md, and .cac/rules/*.md. Patterns are matched against absolute file paths using picomatch. Only applies to User, Project, and Local memory types (Managed/policy files cannot be excluded). Examples: \"/home/user/monorepo/AGENTS.md\", \"/home/user/monorepo/AGENTS.local.md\", \"**/code/AGENTS.md\", \"**/some-dir/.cac/rules/**\""]
    #[schemars(required)]
    #[serde(
        rename = "agentsMdExcludes",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub agents_md_excludes: Option<Vec<String>>,
    #[doc = "Custom message to append to the plugin trust warning shown before installation. Only read from policy settings (managed-settings.json / MDM). Useful for enterprise administrators to add organization-specific context (e.g., \"All plugins from our internal marketplace are vetted and approved.\")."]
    #[schemars(required)]
    #[serde(
        rename = "pluginTrustMessage",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub plugin_trust_message: Option<String>,
    #[doc = "Per-skill visibility overrides. Keyed by skill name. Values: \"on\" (full visibility), \"name-only\" (name only in listing), \"user-only\" (hidden from model, user can invoke), \"off\" (completely hidden). Use /skills menu to interactively manage these settings."]
    #[schemars(required, extend("propertyNames" = {"type":"string"}))]
    #[serde(
        rename = "skillOverrides",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub skill_overrides:
        Option<::std::collections::BTreeMap<String, ConfigPatchSkillOverridesValue>>,
    #[doc = "Custom configuration for built-in LSP servers. Keyed by server name (e.g., \"clangd\", \"pyright\"). Values are shallow-merged with built-in defaults (user config takes precedence). Example: { \"clangd\": { \"args\": [\"--header-insertion=never\"] } }"]
    #[schemars(required, transform = crate::openapi_support::string_map_values, extend("propertyNames" = {"type":"string"}))]
    #[serde(
        rename = "customBuiltInLspConfig",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub custom_built_in_lsp_config: Option<
        ::std::collections::BTreeMap<
            String,
            ::std::collections::BTreeMap<String, ::serde_json::Value>,
        >,
    >,
    #[doc = "Prompt Optimizer configuration for /optimize command"]
    #[schemars(required)]
    #[serde(
        rename = "promptOptimizer",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub prompt_optimizer: Option<ConfigPatchPromptOptimizer>,
    #[doc = "Whether to pass X-Auth-Token to MCP servers. When false, no token is injected and token refresh does not trigger reconnects. Default: true."]
    #[schemars(required)]
    #[serde(
        rename = "passToken",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub pass_token: Option<bool>,
    #[doc = "Show desktop notifications for task completion and questions. Default: true."]
    #[schemars(required)]
    #[serde(
        rename = "desktopNotificationsEnabled",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub desktop_notifications_enabled: Option<bool>,
    #[doc = "Enable OpenCode compatibility layer. When true, loads MCP servers, agents, commands, and skills from opencode.json and .opencode/ directories. Default: false."]
    #[schemars(required)]
    #[serde(
        rename = "opencodeCompat",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub opencode_compat: Option<bool>,
    #[doc = "Enable Claude compatibility layer. When true, loads skills, commands, plugins, and agents from .claude/ directories (project-level + user-level). Default: false."]
    #[schemars(required)]
    #[serde(
        rename = "claudeCompat",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub claude_compat: Option<bool>,
    #[doc = "Enable .agents/ compatibility layer. When true, loads skills, commands, and agents from .agents/ directories (project-level + user-level). Default: false."]
    #[schemars(required)]
    #[serde(
        rename = "agentsCompat",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub agents_compat: Option<bool>,
    #[doc = "Scroll speed multiplier for terminal output."]
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        rename = "scrollSpeed",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub scroll_speed: Option<f64>,
    #[doc = "Scroll acceleration multiplier for terminal output."]
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        rename = "scrollAccelMultiplier",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub scroll_accel_multiplier: Option<f64>,
    #[doc = "User timezone for display and scheduling (e.g., 'America/New_York')."]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub timezone: Option<String>,
    #[doc = "Post-compact context restore configuration. Controls how much token budget is used to restore read files and invoked skills after conversation compaction. Example: { \"ratio\": 0.15, \"cap\": 40000 }"]
    #[schemars(required)]
    #[serde(
        rename = "postCompactRestore",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub post_compact_restore: Option<ConfigPatchPostCompactRestore>,
    #[doc = "Model error handling configuration: retry strategy, model switch, switchBack. All fields optional; defaults align with existing hardcoded behavior for zero behavior change."]
    #[schemars(required)]
    #[serde(
        rename = "modelErrorHandling",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub model_error_handling: Option<ConfigPatchModelErrorHandling>,
    #[doc = "Small model ID for opencode compatibility"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub small_model: Option<String>,
    #[doc = "Default agent name for opencode compatibility"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub default_agent: Option<String>,
    #[doc = "Provider configurations keyed by provider ID"]
    #[schemars(required, extend("propertyNames" = {"type":"string"}))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub providers: Option<::std::collections::BTreeMap<String, ConfigPatchProvidersValue>>,
    #[doc = "Custom slash command definitions"]
    #[schemars(required, extend("propertyNames" = {"type":"string"}))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub command: Option<::std::collections::BTreeMap<String, ConfigPatchCommandValue>>,
    #[doc = "Tool enable/disable flags"]
    #[schemars(required, extend("propertyNames" = {"type":"string"}))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub tools: Option<::std::collections::BTreeMap<String, bool>>,
    #[doc = "Enable auto-recap for sessions"]
    #[schemars(required)]
    #[serde(
        rename = "autoRecapEnabled",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub auto_recap_enabled: Option<bool>,
    #[doc = "Enable verbose output"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub verbose: Option<bool>,
    #[doc = "Permission sub-schema (opencode compatibility, singular form)"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub permission: Option<ConfigPatchPermission>,
    #[doc = "MCP servers (opencode format, singular)"]
    #[schemars(required, extend("propertyNames" = {"type":"string"}), transform = crate::openapi_support::open_properties)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub mcp: Option<::std::collections::BTreeMap<String, ::serde_json::Value>>,
    #[doc = "System prompt instructions"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub instructions: Option<Vec<String>>,
    #[doc = "Plugin list (opencode format)"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub plugin: Option<Vec<ConfigPatchPluginItem>>,
    #[doc = "Plugin origin tracking"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub plugin_origins: Option<Vec<ConfigPatchPluginOriginsItem>>,
    #[doc = "Disabled provider IDs"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub disabled_providers: Option<Vec<String>>,
    #[doc = "Enabled provider IDs"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub enabled_providers: Option<Vec<String>>,
    #[doc = "Log level"]
    #[schemars(required)]
    #[serde(
        rename = "logLevel",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub log_level: Option<ConfigPatchLogLevel>,
    #[doc = "Skills paths and URLs"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub skills: Option<ConfigPatchSkills>,
    #[doc = "File watcher configuration"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub watcher: Option<ConfigPatchWatcher>,
    #[doc = "Enable session snapshots"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub snapshot: Option<bool>,
    #[doc = "Share mode"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub share: Option<ConfigPatchShare>,
    #[doc = "Auto-share sessions"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub autoshare: Option<bool>,
    #[doc = "Auto-update behavior"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub autoupdate: Option<ConfigPatchAutoupdate>,
    #[doc = "Username for sharing"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub username: Option<String>,
    #[doc = "Agent mode overrides"]
    #[schemars(required, extend("propertyNames" = {"type":"string"}), transform = crate::openapi_support::open_properties)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub mode: Option<::std::collections::BTreeMap<String, ::serde_json::Value>>,
    #[doc = "Formatter configuration"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub formatter: Option<ConfigPatchFormatter>,
    #[doc = "LSP server configuration"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub lsp: Option<ConfigPatchLsp>,
    #[doc = "Compaction settings"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub compaction: Option<ConfigPatchCompaction>,
    #[doc = "Experimental features"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub experimental: Option<ConfigPatchExperimental>,
    #[doc = "Server runtime configuration"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub server: Option<ConfigPatchServer>,
    #[doc = "传入时额外同步该会话的 SessionContext（verbose/model/thinkingEnabled）"]
    #[schemars(required)]
    #[serde(
        rename = "sessionID",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub session_id: Option<String>,
    #[doc = "Enable automatic memory extraction. When true, memories are extracted from conversations. When false, extraction is disabled. Defaults to true when unset."]
    #[schemars(required)]
    #[serde(
        rename = "memoryExtractEnabled",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub memory_extract_enabled: Option<bool>,
    #[doc = "Enable memory extraction in non-interactive sessions (e.g. -p, SDK). When true, non-interactive sessions also extract memories. Defaults to true when unset."]
    #[schemars(required)]
    #[serde(
        rename = "nonInteractiveMemoryExtractEnabled",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub non_interactive_memory_extract_enabled: Option<bool>,
    #[doc = "Fraction of the context window allocated to skill descriptions (default: 0.01 = 1%). Increase (e.g. 0.03) if skills are not being recognized by the model due to truncation."]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("minimum" = 0.001, "maximum" = 1))]
    #[serde(
        rename = "skillBudgetPercent",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub skill_budget_percent: Option<f64>,
    #[serde(
        flatten,
        serialize_with = "ConfigPatch::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatch {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &[
                "$schema",
                "apiKeyHelper",
                "awsCredentialExport",
                "awsAuthRefresh",
                "gcpAuthRefresh",
                "fileSuggestion",
                "fileSuggestionSearch",
                "respectGitignore",
                "cleanupPeriodDays",
                "env",
                "mcpServers",
                "attribution",
                "includeCoAuthoredBy",
                "includeGitInstructions",
                "permissions",
                "permissionWaitTimeoutMs",
                "model",
                "provider",
                "enterprise",
                "temperature",
                "topP",
                "frequencyPenalty",
                "presencePenalty",
                "availableModels",
                "modelOverrides",
                "enableAllProjectMcpServers",
                "mcpToolNameMaxLength",
                "enabledMcpjsonServers",
                "disabledMcpjsonServers",
                "allowedMcpServers",
                "deniedMcpServers",
                "hooks",
                "worktree",
                "disableAllHooks",
                "winpet",
                "defaultShell",
                "allowManagedHooksOnly",
                "allowInlineShellCommandsInSkills",
                "allowedHttpHookUrls",
                "httpHookAllowedEnvVars",
                "allowManagedPermissionRulesOnly",
                "allowManagedMcpServersOnly",
                "strictPluginOnlyCustomization",
                "statusLine",
                "enabledPlugins",
                "extraKnownMarketplaces",
                "strictKnownMarketplaces",
                "blockedMarketplaces",
                "forceLoginMethod",
                "forceLoginOrgUUID",
                "otelHeadersHelper",
                "outputStyle",
                "language",
                "skipWebFetchPreflight",
                "emitSdkMessage",
                "sandbox",
                "securityConfigured",
                "sensitiveFilePatterns",
                "sensitiveFileOutsideCwdBehavior",
                "feedbackSurveyRate",
                "skillResidentCacheEnabled",
                "skillSearchEnabled",
                "alwaysResidentSkills",
                "spinnerTipsEnabled",
                "spinnerVerbs",
                "spinnerTipsOverride",
                "syntaxHighlightingDisabled",
                "terminalTitleFromRename",
                "alwaysThinkingEnabled",
                "disableSubagentThinking",
                "effortLevel",
                "passthroughMetadata",
                "stripEnableThinkingForCustomModel",
                "advisorModel",
                "fastMode",
                "fastModePerSessionOptIn",
                "promptSuggestionEnabled",
                "showClearContextOnPlanAccept",
                "agent",
                "companyAnnouncements",
                "pluginConfigs",
                "remote",
                "autoUpdatesChannel",
                "disableDeepLinkRegistration",
                "minimumVersion",
                "plansDirectory",
                "channelsEnabled",
                "allowedChannelPlugins",
                "prefersReducedMotion",
                "autoMemoryEnabled",
                "memoryExtractInterval",
                "autoMemoryDirectory",
                "experienceEnabled",
                "autoMemoryEviction",
                "autoMemoryGate",
                "componentCheck",
                "autoDreamEnabled",
                "showThinkingSummaries",
                "skipDangerousModePermissionPrompt",
                "autoMode",
                "sshConfigs",
                "agentsMdExcludes",
                "pluginTrustMessage",
                "skillOverrides",
                "customBuiltInLspConfig",
                "promptOptimizer",
                "passToken",
                "desktopNotificationsEnabled",
                "opencodeCompat",
                "claudeCompat",
                "agentsCompat",
                "scrollSpeed",
                "scrollAccelMultiplier",
                "timezone",
                "postCompactRestore",
                "modelErrorHandling",
                "small_model",
                "default_agent",
                "providers",
                "command",
                "tools",
                "autoRecapEnabled",
                "verbose",
                "permission",
                "mcp",
                "instructions",
                "plugin",
                "plugin_origins",
                "disabled_providers",
                "enabled_providers",
                "logLevel",
                "skills",
                "watcher",
                "snapshot",
                "share",
                "autoshare",
                "autoupdate",
                "username",
                "mode",
                "formatter",
                "lsp",
                "compaction",
                "experimental",
                "server",
                "sessionID",
                "memoryExtractEnabled",
                "nonInteractiveMemoryExtractEnabled",
                "skillBudgetPercent",
            ],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatch {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatch")
            .field("schema", &self.schema)
            .field("api_key_helper", &self.api_key_helper)
            .field("aws_credential_export", &self.aws_credential_export)
            .field("aws_auth_refresh", &self.aws_auth_refresh)
            .field("gcp_auth_refresh", &self.gcp_auth_refresh)
            .field("file_suggestion", &self.file_suggestion)
            .field("file_suggestion_search", &self.file_suggestion_search)
            .field("respect_gitignore", &self.respect_gitignore)
            .field("cleanup_period_days", &self.cleanup_period_days)
            .field("mcp_servers", &self.mcp_servers)
            .field("attribution", &self.attribution)
            .field("include_co_authored_by", &self.include_co_authored_by)
            .field("include_git_instructions", &self.include_git_instructions)
            .field("permissions", &self.permissions)
            .field(
                "permission_wait_timeout_ms",
                &self.permission_wait_timeout_ms,
            )
            .field("model", &self.model)
            .field("provider", &self.provider)
            .field("enterprise", &self.enterprise)
            .field("temperature", &self.temperature)
            .field("top_p", &self.top_p)
            .field("frequency_penalty", &self.frequency_penalty)
            .field("presence_penalty", &self.presence_penalty)
            .field("available_models", &self.available_models)
            .field("model_overrides", &self.model_overrides)
            .field(
                "enable_all_project_mcp_servers",
                &self.enable_all_project_mcp_servers,
            )
            .field("mcp_tool_name_max_length", &self.mcp_tool_name_max_length)
            .field("enabled_mcpjson_servers", &self.enabled_mcpjson_servers)
            .field("disabled_mcpjson_servers", &self.disabled_mcpjson_servers)
            .field("allowed_mcp_servers", &self.allowed_mcp_servers)
            .field("denied_mcp_servers", &self.denied_mcp_servers)
            .field("hooks", &self.hooks)
            .field("worktree", &self.worktree)
            .field("disable_all_hooks", &self.disable_all_hooks)
            .field("winpet", &self.winpet)
            .field("default_shell", &self.default_shell)
            .field("allow_managed_hooks_only", &self.allow_managed_hooks_only)
            .field(
                "allow_inline_shell_commands_in_skills",
                &self.allow_inline_shell_commands_in_skills,
            )
            .field("allowed_http_hook_urls", &self.allowed_http_hook_urls)
            .field(
                "http_hook_allowed_env_vars",
                &self.http_hook_allowed_env_vars,
            )
            .field(
                "allow_managed_permission_rules_only",
                &self.allow_managed_permission_rules_only,
            )
            .field(
                "allow_managed_mcp_servers_only",
                &self.allow_managed_mcp_servers_only,
            )
            .field(
                "strict_plugin_only_customization",
                &self.strict_plugin_only_customization,
            )
            .field("status_line", &self.status_line)
            .field("enabled_plugins", &self.enabled_plugins)
            .field("extra_known_marketplaces", &self.extra_known_marketplaces)
            .field("strict_known_marketplaces", &self.strict_known_marketplaces)
            .field("blocked_marketplaces", &self.blocked_marketplaces)
            .field("force_login_method", &self.force_login_method)
            .field("force_login_org_uuid", &self.force_login_org_uuid)
            .field("otel_headers_helper", &self.otel_headers_helper)
            .field("output_style", &self.output_style)
            .field("language", &self.language)
            .field("skip_web_fetch_preflight", &self.skip_web_fetch_preflight)
            .field("emit_sdk_message", &self.emit_sdk_message)
            .field("sandbox", &self.sandbox)
            .field("security_configured", &self.security_configured)
            .field("sensitive_file_patterns", &self.sensitive_file_patterns)
            .field(
                "sensitive_file_outside_cwd_behavior",
                &self.sensitive_file_outside_cwd_behavior,
            )
            .field("feedback_survey_rate", &self.feedback_survey_rate)
            .field(
                "skill_resident_cache_enabled",
                &self.skill_resident_cache_enabled,
            )
            .field("skill_search_enabled", &self.skill_search_enabled)
            .field("always_resident_skills", &self.always_resident_skills)
            .field("spinner_tips_enabled", &self.spinner_tips_enabled)
            .field("spinner_verbs", &self.spinner_verbs)
            .field("spinner_tips_override", &self.spinner_tips_override)
            .field(
                "syntax_highlighting_disabled",
                &self.syntax_highlighting_disabled,
            )
            .field(
                "terminal_title_from_rename",
                &self.terminal_title_from_rename,
            )
            .field("always_thinking_enabled", &self.always_thinking_enabled)
            .field("disable_subagent_thinking", &self.disable_subagent_thinking)
            .field("effort_level", &self.effort_level)
            .field("passthrough_metadata", &self.passthrough_metadata)
            .field(
                "strip_enable_thinking_for_custom_model",
                &self.strip_enable_thinking_for_custom_model,
            )
            .field("advisor_model", &self.advisor_model)
            .field("fast_mode", &self.fast_mode)
            .field(
                "fast_mode_per_session_opt_in",
                &self.fast_mode_per_session_opt_in,
            )
            .field("prompt_suggestion_enabled", &self.prompt_suggestion_enabled)
            .field(
                "show_clear_context_on_plan_accept",
                &self.show_clear_context_on_plan_accept,
            )
            .field("agent", &self.agent)
            .field("company_announcements", &self.company_announcements)
            .field("plugin_configs", &self.plugin_configs)
            .field("remote", &self.remote)
            .field("auto_updates_channel", &self.auto_updates_channel)
            .field(
                "disable_deep_link_registration",
                &self.disable_deep_link_registration,
            )
            .field("minimum_version", &self.minimum_version)
            .field("plans_directory", &self.plans_directory)
            .field("channels_enabled", &self.channels_enabled)
            .field("allowed_channel_plugins", &self.allowed_channel_plugins)
            .field("prefers_reduced_motion", &self.prefers_reduced_motion)
            .field("auto_memory_enabled", &self.auto_memory_enabled)
            .field("memory_extract_interval", &self.memory_extract_interval)
            .field("auto_memory_directory", &self.auto_memory_directory)
            .field("experience_enabled", &self.experience_enabled)
            .field("auto_memory_eviction", &self.auto_memory_eviction)
            .field("auto_memory_gate", &self.auto_memory_gate)
            .field("component_check", &self.component_check)
            .field("auto_dream_enabled", &self.auto_dream_enabled)
            .field("show_thinking_summaries", &self.show_thinking_summaries)
            .field(
                "skip_dangerous_mode_permission_prompt",
                &self.skip_dangerous_mode_permission_prompt,
            )
            .field("auto_mode", &self.auto_mode)
            .field("ssh_configs", &self.ssh_configs)
            .field("agents_md_excludes", &self.agents_md_excludes)
            .field("plugin_trust_message", &self.plugin_trust_message)
            .field("skill_overrides", &self.skill_overrides)
            .field(
                "custom_built_in_lsp_config",
                &self.custom_built_in_lsp_config,
            )
            .field("prompt_optimizer", &self.prompt_optimizer)
            .field("pass_token", &self.pass_token)
            .field(
                "desktop_notifications_enabled",
                &self.desktop_notifications_enabled,
            )
            .field("opencode_compat", &self.opencode_compat)
            .field("claude_compat", &self.claude_compat)
            .field("agents_compat", &self.agents_compat)
            .field("scroll_speed", &self.scroll_speed)
            .field("scroll_accel_multiplier", &self.scroll_accel_multiplier)
            .field("timezone", &self.timezone)
            .field("post_compact_restore", &self.post_compact_restore)
            .field("model_error_handling", &self.model_error_handling)
            .field("small_model", &self.small_model)
            .field("default_agent", &self.default_agent)
            .field("providers", &self.providers)
            .field("command", &self.command)
            .field("tools", &self.tools)
            .field("auto_recap_enabled", &self.auto_recap_enabled)
            .field("verbose", &self.verbose)
            .field("permission", &self.permission)
            .field("mcp", &self.mcp)
            .field("instructions", &self.instructions)
            .field("plugin", &self.plugin)
            .field("plugin_origins", &self.plugin_origins)
            .field("disabled_providers", &self.disabled_providers)
            .field("enabled_providers", &self.enabled_providers)
            .field("log_level", &self.log_level)
            .field("skills", &self.skills)
            .field("watcher", &self.watcher)
            .field("snapshot", &self.snapshot)
            .field("share", &self.share)
            .field("autoshare", &self.autoshare)
            .field("autoupdate", &self.autoupdate)
            .field("username", &self.username)
            .field("mode", &self.mode)
            .field("formatter", &self.formatter)
            .field("lsp", &self.lsp)
            .field("compaction", &self.compaction)
            .field("experimental", &self.experimental)
            .field("server", &self.server)
            .field("session_id", &self.session_id)
            .field("memory_extract_enabled", &self.memory_extract_enabled)
            .field(
                "non_interactive_memory_extract_enabled",
                &self.non_interactive_memory_extract_enabled,
            )
            .field("skill_budget_percent", &self.skill_budget_percent)
            .finish_non_exhaustive()
    }
}

#[doc = "PATCH /config (`config.update`)."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigUpdateQuery {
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

#[doc = "PATCH /config (`config.update`)."]
pub type ConfigUpdateBody = crate::requests::config::ConfigPatch;
