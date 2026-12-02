#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigInfoFileSuggestionType {
    #[serde(rename = "command")]
    Command,
}

#[doc = "Custom file suggestion configuration for @ mentions"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoFileSuggestion {
    #[serde(rename = "type")]
    pub field_type: ConfigInfoFileSuggestionType,
    pub command: String,
}

#[doc = "Built-in file suggestion search configuration"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoFileSuggestionSearch {
    #[doc = "Additional ripgrep glob patterns to exclude from built-in file suggestions."]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub exclude: Option<Vec<String>>,
    #[doc = "Ripgrep glob patterns to remove from default and configured file suggestion exclusions."]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub allow: Option<Vec<String>>,
    #[doc = "Whether to follow symlinks during file index scan (default: false)."]
    #[schemars(required)]
    #[serde(
        rename = "followSymlinks",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub follow_symlinks: Option<bool>,
}

#[doc = "Customize attribution text for commits and PRs. Each field defaults to the standard CodeAgent attribution if not set."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoAttribution {
    #[doc = "Attribution text for git commits, including any trailers. Empty string hides attribution."]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub commit: Option<String>,
    #[doc = "Attribution text for pull request descriptions. Empty string hides attribution."]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub pr: Option<String>,
}

#[doc = "Git worktree configuration for --worktree flag."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoWorktree {
    #[doc = "Directories to symlink from main repository to worktrees to avoid disk bloat. Must be explicitly configured - no directories are symlinked by default. Common examples: \"node_modules\", \".cache\", \".bin\""]
    #[schemars(required)]
    #[serde(
        rename = "symlinkDirectories",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub symlink_directories: Option<Vec<String>>,
    #[doc = "Directories to include when creating worktrees, via git sparse-checkout (cone mode). Dramatically faster in large monorepos — only the listed paths are written to disk."]
    #[schemars(required)]
    #[serde(
        rename = "sparsePaths",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub sparse_paths: Option<Vec<String>>,
    #[doc = "Base branch for worktree creation. When set, overrides the default behavior of basing worktrees on the current branch. Use a remote ref like \"origin/main\" or a local branch name like \"develop\"."]
    #[schemars(required)]
    #[serde(
        rename = "baseBranch",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub base_branch: Option<String>,
}

#[doc = "Override WinPet hook endpoint discovery."]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoWinpetEndpoint {
    #[schemars(transform = crate::openapi_support::without_number_format, extend("minimum" = 1, "maximum" = 65535))]
    pub port: i64,
    #[schemars(extend("pattern" = "^[a-f0-9]{64}$"))]
    pub token: String,
}
impl ::std::fmt::Debug for ConfigInfoWinpetEndpoint {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigInfoWinpetEndpoint")
            .field("port", &self.port)
            .finish_non_exhaustive()
    }
}

#[doc = "WinPet desktop companion integration."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoWinpet {
    #[doc = "Enable WinPet desktop companion integration. Default: true when installed."]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub enabled: Option<bool>,
    #[doc = "Override WinPet hook endpoint discovery."]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub endpoint: Option<ConfigInfoWinpetEndpoint>,
}

#[doc = "Default shell for input-box ! commands. Defaults to 'bash' on all platforms (no Windows auto-flip)."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum ConfigInfoDefaultShell {
    #[serde(rename = "bash")]
    Bash,
    #[serde(rename = "powershell")]
    Powershell,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum ConfigInfoStrictPluginOnlyCustomizationVariant2Item {
    #[serde(rename = "skills")]
    Skills,
    #[serde(rename = "agents")]
    Agents,
    #[serde(rename = "hooks")]
    Hooks,
    #[serde(rename = "mcp")]
    Mcp,
}

#[doc = "When set in managed settings, blocks non-plugin customization sources for the listed surfaces. Array form locks specific surfaces (e.g. [\"skills\", \"hooks\"]); `true` locks all four; `false` is an explicit no-op. Blocked: ~/.cac/{surface}/, .cac/{surface}/ (project), settings.json hooks, .mcp.json. NOT blocked: plugin-provided customizations. Composes with strictKnownMarketplaces for end-to-end admin control — plugins gated by marketplace allowlist, everything else blocked here."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(untagged)]
pub enum ConfigInfoStrictPluginOnlyCustomization {
    Variant1(bool),
    Variant2(Vec<ConfigInfoStrictPluginOnlyCustomizationVariant2Item>),
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigInfoStatusLineType {
    #[serde(rename = "command")]
    Command,
}

#[doc = "Custom status line display configuration"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoStatusLine {
    #[serde(rename = "type")]
    pub field_type: ConfigInfoStatusLineType,
    pub command: String,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub padding: Option<f64>,
}

#[doc = "Force a specific login method: \"codeagentai\" for CodeAgent Pro/Max, \"console\" for Console billing"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum ConfigInfoForceLoginMethod {
    #[serde(rename = "codeagentai")]
    Codeagentai,
    #[serde(rename = "console")]
    Console,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum ConfigInfoSpinnerVerbsMode {
    #[serde(rename = "append")]
    Append,
    #[serde(rename = "replace")]
    Replace,
}

#[doc = "Customize spinner verbs. mode: \"append\" adds verbs to defaults, \"replace\" uses only your verbs."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoSpinnerVerbs {
    pub mode: ConfigInfoSpinnerVerbsMode,
    pub verbs: Vec<String>,
}

#[doc = "Override spinner tips. tips: array of tip strings. excludeDefault: if true, only show custom tips (default: false)."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoSpinnerTipsOverride {
    #[schemars(required)]
    #[serde(
        rename = "excludeDefault",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub exclude_default: Option<bool>,
    pub tips: Vec<String>,
}

#[doc = "Remote session configuration"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoRemote {
    #[doc = "Default environment ID to use for remote sessions"]
    #[schemars(required)]
    #[serde(
        rename = "defaultEnvironmentId",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub default_environment_id: Option<String>,
}

#[doc = "Release channel for auto-updates (latest or stable)"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum ConfigInfoAutoUpdatesChannel {
    #[serde(rename = "latest")]
    Latest,
    #[serde(rename = "stable")]
    Stable,
}

#[doc = "Prevent codeagentcli:// protocol handler registration with the OS"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum ConfigInfoDisableDeepLinkRegistration {
    #[serde(rename = "disable")]
    Disable,
}

#[doc = "Memory eviction configuration for auto-memory."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoAutoMemoryEviction {
    #[doc = "Maximum number of memory files per project directory before auto-eviction triggers (default: 100)."]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("minimum" = 1, "maximum" = 9007199254740991_i64))]
    #[serde(
        rename = "maxFiles",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub max_files: Option<i64>,
    #[doc = "Memories older than this many days are candidates for eviction (default: 15)."]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("minimum" = 1, "maximum" = 9007199254740991_i64))]
    #[serde(
        rename = "maxAgeDays",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub max_age_days: Option<i64>,
    #[doc = "Memories with fewer than this many recalls are candidates for eviction (default: 3)."]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("minimum" = 0, "maximum" = 9007199254740991_i64))]
    #[serde(
        rename = "minRecallCount",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub min_recall_count: Option<i64>,
    #[doc = "New memories are protected from eviction for this many days (default: 3)."]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("minimum" = 0, "maximum" = 9007199254740991_i64))]
    #[serde(
        rename = "protectionDays",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub protection_days: Option<i64>,
}

#[doc = "Adaptive memory extraction gate configuration."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoAutoMemoryGate {
    #[doc = "Master switch for the adaptive memory extraction gate."]
    #[schemars(extend("default" = true))]
    #[serde(rename = "adaptiveGateEnabled")]
    pub adaptive_gate_enabled: bool,
    #[doc = "Enable extraction on ordinary turns when gate decides. When false, only compact-triggered hard_attempt runs."]
    #[schemars(extend("default" = true))]
    #[serde(rename = "ordinaryTurnExtractionEnabled")]
    pub ordinary_turn_extraction_enabled: bool,
    #[doc = "Enable pre-compact hard_attempt extraction. When false, compact falls back to draining in-flight only."]
    #[schemars(extend("default" = true))]
    #[serde(rename = "compactHardAttemptEnabled")]
    pub compact_hard_attempt_enabled: bool,
    #[doc = "Cooldown window between ordinary-turn extractions in milliseconds."]
    #[schemars(transform = crate::openapi_support::without_number_format, extend("default" = 600000, "minimum" = 0, "maximum" = 9007199254740991_i64))]
    #[serde(rename = "cooldownMs")]
    pub cooldown_ms: i64,
    #[doc = "Context pressure threshold ratio (totalTokens / autoCompactThreshold) above which the context_pressure signal triggers."]
    #[schemars(transform = crate::openapi_support::without_number_format, extend("default" = 0.65, "minimum" = 0, "maximum" = 1))]
    #[serde(rename = "contextPressureRatio")]
    pub context_pressure_ratio: f64,
    #[doc = "Minimum tool_use count since cursor for the tool_calls_enough signal."]
    #[schemars(transform = crate::openapi_support::without_number_format, extend("default" = 8, "minimum" = 0, "maximum" = 9007199254740991_i64))]
    #[serde(rename = "toolCallsBetweenExtractions")]
    pub tool_calls_between_extractions: i64,
    #[doc = "Maximum wait for compact-triggered hard_attempt extractor to finish in milliseconds. 0 means non-blocking."]
    #[schemars(transform = crate::openapi_support::without_number_format, extend("default" = 0, "minimum" = 0, "maximum" = 9007199254740991_i64))]
    #[serde(rename = "compactBarrierTimeoutMs")]
    pub compact_barrier_timeout_ms: i64,
    #[doc = "Ratio factor for the ordinary-turn mid-tier threshold. normalDeltaTokens = autoCompactThreshold × normalDeltaRatio."]
    #[schemars(transform = crate::openapi_support::without_number_format, extend("default" = 0.1, "minimum" = 0, "maximum" = 1))]
    #[serde(rename = "normalDeltaRatio")]
    pub normal_delta_ratio: f64,
    #[doc = "Ratio factor for the ordinary-turn high-tier threshold. highDeltaTokens = autoCompactThreshold × highDeltaRatio."]
    #[schemars(transform = crate::openapi_support::without_number_format, extend("default" = 0.2, "minimum" = 0, "maximum" = 1))]
    #[serde(rename = "highDeltaRatio")]
    pub high_delta_ratio: f64,
    #[doc = "Absolute upper cap for normalDeltaTokens (autoCompactThreshold × normalDeltaRatio). Prevents large-context models (e.g. 1M) from computing an oversized threshold that rarely triggers extraction. Default 20000 keeps 200K models unchanged."]
    #[schemars(transform = crate::openapi_support::without_number_format, extend("default" = 20000, "minimum" = 0, "maximum" = 9007199254740991_i64))]
    #[serde(rename = "normalDeltaTokensCap")]
    pub normal_delta_tokens_cap: i64,
    #[doc = "Absolute upper cap for highDeltaTokens (autoCompactThreshold × highDeltaRatio). Maintains 1:2 ratio with normalDeltaTokensCap. Default 40000 keeps 200K models unchanged."]
    #[schemars(transform = crate::openapi_support::without_number_format, extend("default" = 40000, "minimum" = 0, "maximum" = 9007199254740991_i64))]
    #[serde(rename = "highDeltaTokensCap")]
    pub high_delta_tokens_cap: i64,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoComponentCheckVariant2 {
    #[schemars(extend("default" = true))]
    pub enabled: bool,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub skills: Option<bool>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub commands: Option<bool>,
    #[schemars(required)]
    #[serde(
        rename = "mcpServers",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub mcp_servers: Option<bool>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub agents: Option<bool>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub plugins: Option<bool>,
}

#[doc = "Control automatic component checking and installation. true=check all, false=skip all, or specify per-type overrides."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(untagged)]
pub enum ConfigInfoComponentCheck {
    Variant1(bool),
    Variant2(ConfigInfoComponentCheckVariant2),
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoSshConfigsItem {
    #[doc = "Unique identifier for this SSH config. Used to match configs across settings sources."]
    pub id: String,
    #[doc = "Display name for the SSH connection"]
    pub name: String,
    #[doc = "SSH host in format \"user@hostname\" or \"hostname\", or a host alias from ~/.ssh/config"]
    #[serde(rename = "sshHost")]
    pub ssh_host: String,
    #[doc = "SSH port (default: 22)"]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("minimum" = -9007199254740991_i64, "maximum" = 9007199254740991_i64))]
    #[serde(
        rename = "sshPort",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub ssh_port: Option<i64>,
    #[doc = "Path to SSH identity file (private key)"]
    #[schemars(required)]
    #[serde(
        rename = "sshIdentityFile",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub ssh_identity_file: Option<String>,
    #[doc = "Default working directory on the remote host. Supports tilde expansion (e.g. ~/projects). If not specified, defaults to the remote user home directory. Can be overridden by the [dir] positional argument in `codeagent ssh <config> [dir]`."]
    #[schemars(required)]
    #[serde(
        rename = "startDirectory",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub start_directory: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum ConfigInfoSkillOverridesValue {
    #[serde(rename = "on")]
    On,
    #[serde(rename = "name-only")]
    NameOnly,
    #[serde(rename = "user-only")]
    UserOnly,
    #[serde(rename = "off")]
    Off,
}

#[doc = "Post-compact context restore configuration. Controls how much token budget is used to restore read files and invoked skills after conversation compaction. Example: { \"ratio\": 0.15, \"cap\": 40000 }"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoPostCompactRestore {
    #[doc = "Restore budget as a fraction of effective input budget (default: 0.10). E.g., 0.15 = 15% of the model context window is used for post-compact restore."]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("minimum" = 0, "maximum" = 1))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub ratio: Option<f64>,
    #[doc = "Maximum restore budget in tokens (default: 30000). The actual budget is min(cap, effectiveInputBudget * ratio)."]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("exclusiveMinimum" = 0, "maximum" = 9007199254740991_i64))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub cap: Option<i64>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoCommandValue {
    pub template: String,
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
    pub agent: Option<String>,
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
    pub subtask: Option<bool>,
}

#[doc = "Log level"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum ConfigInfoLogLevel {
    #[serde(rename = "trace")]
    Trace,
    #[serde(rename = "debug")]
    Debug,
    #[serde(rename = "info")]
    Info,
    #[serde(rename = "warn")]
    Warn,
    #[serde(rename = "error")]
    Error,
}

#[doc = "File watcher configuration"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoWatcher {
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub ignore: Option<Vec<String>>,
}

#[doc = "Share mode"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum ConfigInfoShare {
    #[serde(rename = "manual")]
    Manual,
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "disabled")]
    Disabled,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigInfoAutoupdateVariant2 {
    #[serde(rename = "notify")]
    Notify,
}

#[doc = "Auto-update behavior"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(untagged)]
pub enum ConfigInfoAutoupdate {
    Variant1(bool),
    Variant2(ConfigInfoAutoupdateVariant2),
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::open_properties)]
pub struct ConfigInfoFormatterVariant2Value {
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub disabled: Option<bool>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub command: Option<Vec<String>>,
    #[schemars(required, extend("propertyNames" = {"type":"string"}))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub environment: Option<::std::collections::BTreeMap<String, String>>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub extensions: Option<Vec<String>>,
    #[serde(
        flatten,
        serialize_with = "ConfigInfoFormatterVariant2Value::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigInfoFormatterVariant2Value {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["disabled", "command", "environment", "extensions"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigInfoFormatterVariant2Value {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigInfoFormatterVariant2Value")
            .field("disabled", &self.disabled)
            .field("command", &self.command)
            .field("environment", &self.environment)
            .field("extensions", &self.extensions)
            .finish_non_exhaustive()
    }
}

#[doc = "Formatter configuration"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(untagged)]
pub enum ConfigInfoFormatter {
    Variant1(crate::LiteralBool<false>),
    #[schemars(extend("propertyNames" = {"type":"string"}))]
    Variant2(::std::collections::BTreeMap<String, ConfigInfoFormatterVariant2Value>),
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoLspVariant2ValueVariant1 {
    pub disabled: crate::LiteralBool<true>,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::open_properties)]
pub struct ConfigInfoLspVariant2ValueVariant2 {
    pub command: Vec<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub extensions: Option<Vec<String>>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub disabled: Option<bool>,
    #[schemars(required, extend("propertyNames" = {"type":"string"}))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub env: Option<::std::collections::BTreeMap<String, String>>,
    #[schemars(required, extend("propertyNames" = {"type":"string"}), transform = crate::openapi_support::open_properties)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub initialization: Option<::std::collections::BTreeMap<String, ::serde_json::Value>>,
    #[serde(
        flatten,
        serialize_with = "ConfigInfoLspVariant2ValueVariant2::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigInfoLspVariant2ValueVariant2 {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["command", "extensions", "disabled", "env", "initialization"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigInfoLspVariant2ValueVariant2 {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigInfoLspVariant2ValueVariant2")
            .field("command", &self.command)
            .field("extensions", &self.extensions)
            .field("disabled", &self.disabled)
            .field("initialization", &self.initialization)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(untagged)]
pub enum ConfigInfoLspVariant2Value {
    Variant1(ConfigInfoLspVariant2ValueVariant1),
    #[schemars(transform = crate::openapi_support::open_properties)]
    Variant2(ConfigInfoLspVariant2ValueVariant2),
}

#[doc = "LSP server configuration"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(untagged)]
pub enum ConfigInfoLsp {
    Variant1(crate::LiteralBool<false>),
    #[schemars(extend("propertyNames" = {"type":"string"}))]
    Variant2(::std::collections::BTreeMap<String, ConfigInfoLspVariant2Value>),
}

#[doc = "Compaction settings"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoCompaction {
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub auto: Option<bool>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub prune: Option<bool>,
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("minimum" = 0, "maximum" = 9007199254740991_i64))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub reserved: Option<i64>,
}

#[doc = "Experimental features"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoExperimental {
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub disable_paste_summary: Option<bool>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub batch_tool: Option<bool>,
    #[schemars(required)]
    #[serde(
        rename = "openTelemetry",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub open_telemetry: Option<bool>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub primary_tools: Option<Vec<String>>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub continue_loop_on_deny: Option<bool>,
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("exclusiveMinimum" = 0, "maximum" = 9007199254740991_i64))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub mcp_timeout: Option<i64>,
}

#[doc = "Server runtime configuration"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoServer {
    #[doc = "Server listen port"]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("exclusiveMinimum" = 0, "maximum" = 9007199254740991_i64))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub port: Option<i64>,
    #[doc = "Server listen hostname"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub hostname: Option<String>,
    #[doc = "Enable mDNS discovery"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub mdns: Option<bool>,
    #[doc = "mDNS domain"]
    #[schemars(required)]
    #[serde(
        rename = "mdnsDomain",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub mdns_domain: Option<String>,
    #[doc = "Allowed CORS origins"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub cors: Option<Vec<String>>,
    #[doc = "Maximum concurrent active prompts (default: 4)"]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("minimum" = 1, "maximum" = 9007199254740991_i64))]
    #[serde(
        rename = "maxActivePrompts",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub max_active_prompts: Option<i64>,
    #[doc = "Maximum concurrent write prompts per workspace (default: 4)"]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("minimum" = 1, "maximum" = 9007199254740991_i64))]
    #[serde(
        rename = "maxActivePromptsPerWorkspace",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub max_active_prompts_per_workspace: Option<i64>,
}
