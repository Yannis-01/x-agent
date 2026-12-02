#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchFileSuggestionType {
    #[serde(rename = "command")]
    Command,
}

#[doc = "Custom file suggestion configuration for @ mentions"]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchFileSuggestion {
    #[serde(rename = "type")]
    pub field_type: ConfigPatchFileSuggestionType,
    pub command: String,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchFileSuggestion::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchFileSuggestion {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["type", "command"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchFileSuggestion {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchFileSuggestion")
            .field("field_type", &self.field_type)
            .field("command", &self.command)
            .finish_non_exhaustive()
    }
}

#[doc = "Built-in file suggestion search configuration"]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchFileSuggestionSearch {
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
    #[serde(
        flatten,
        serialize_with = "ConfigPatchFileSuggestionSearch::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchFileSuggestionSearch {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["exclude", "allow", "followSymlinks"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchFileSuggestionSearch {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchFileSuggestionSearch")
            .field("exclude", &self.exclude)
            .field("allow", &self.allow)
            .field("follow_symlinks", &self.follow_symlinks)
            .finish_non_exhaustive()
    }
}

#[doc = "Customize attribution text for commits and PRs. Each field defaults to the standard CodeAgent attribution if not set."]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchAttribution {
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
    #[serde(
        flatten,
        serialize_with = "ConfigPatchAttribution::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchAttribution {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["commit", "pr"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchAttribution {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchAttribution")
            .field("commit", &self.commit)
            .field("pr", &self.pr)
            .finish_non_exhaustive()
    }
}

#[doc = "Git worktree configuration for --worktree flag."]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchWorktree {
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
    #[serde(
        flatten,
        serialize_with = "ConfigPatchWorktree::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchWorktree {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["symlinkDirectories", "sparsePaths", "baseBranch"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchWorktree {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchWorktree")
            .field("symlink_directories", &self.symlink_directories)
            .field("sparse_paths", &self.sparse_paths)
            .field("base_branch", &self.base_branch)
            .finish_non_exhaustive()
    }
}

#[doc = "Override WinPet hook endpoint discovery."]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchWinpetEndpoint {
    #[schemars(transform = crate::openapi_support::without_number_format, extend("minimum" = 1, "maximum" = 65535))]
    pub port: i64,
    #[schemars(extend("pattern" = "^[a-f0-9]{64}$"))]
    pub token: String,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchWinpetEndpoint::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchWinpetEndpoint {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["port", "token"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchWinpetEndpoint {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchWinpetEndpoint")
            .field("port", &self.port)
            .finish_non_exhaustive()
    }
}

#[doc = "WinPet desktop companion integration."]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchWinpet {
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
    pub endpoint: Option<ConfigPatchWinpetEndpoint>,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchWinpet::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchWinpet {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["enabled", "endpoint"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchWinpet {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchWinpet")
            .field("enabled", &self.enabled)
            .field("endpoint", &self.endpoint)
            .finish_non_exhaustive()
    }
}

#[doc = "Default shell for input-box ! commands. Defaults to 'bash' on all platforms (no Windows auto-flip)."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum ConfigPatchDefaultShell {
    #[serde(rename = "bash")]
    Bash,
    #[serde(rename = "powershell")]
    Powershell,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum ConfigPatchStrictPluginOnlyCustomizationVariant2Item {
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
pub enum ConfigPatchStrictPluginOnlyCustomization {
    Variant1(bool),
    Variant2(Vec<ConfigPatchStrictPluginOnlyCustomizationVariant2Item>),
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchStatusLineType {
    #[serde(rename = "command")]
    Command,
}

#[doc = "Custom status line display configuration"]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchStatusLine {
    #[serde(rename = "type")]
    pub field_type: ConfigPatchStatusLineType,
    pub command: String,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub padding: Option<f64>,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchStatusLine::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchStatusLine {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["type", "command", "padding"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchStatusLine {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchStatusLine")
            .field("field_type", &self.field_type)
            .field("command", &self.command)
            .field("padding", &self.padding)
            .finish_non_exhaustive()
    }
}

#[doc = "Force a specific login method: \"codeagentai\" for CodeAgent Pro/Max, \"console\" for Console billing"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum ConfigPatchForceLoginMethod {
    #[serde(rename = "codeagentai")]
    Codeagentai,
    #[serde(rename = "console")]
    Console,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum ConfigPatchSpinnerVerbsMode {
    #[serde(rename = "append")]
    Append,
    #[serde(rename = "replace")]
    Replace,
}

#[doc = "Customize spinner verbs. mode: \"append\" adds verbs to defaults, \"replace\" uses only your verbs."]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchSpinnerVerbs {
    pub mode: ConfigPatchSpinnerVerbsMode,
    pub verbs: Vec<String>,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchSpinnerVerbs::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchSpinnerVerbs {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["mode", "verbs"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchSpinnerVerbs {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchSpinnerVerbs")
            .field("mode", &self.mode)
            .field("verbs", &self.verbs)
            .finish_non_exhaustive()
    }
}

#[doc = "Override spinner tips. tips: array of tip strings. excludeDefault: if true, only show custom tips (default: false)."]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchSpinnerTipsOverride {
    #[schemars(required)]
    #[serde(
        rename = "excludeDefault",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub exclude_default: Option<bool>,
    pub tips: Vec<String>,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchSpinnerTipsOverride::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchSpinnerTipsOverride {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["excludeDefault", "tips"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchSpinnerTipsOverride {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchSpinnerTipsOverride")
            .field("exclude_default", &self.exclude_default)
            .field("tips", &self.tips)
            .finish_non_exhaustive()
    }
}

#[doc = "Remote session configuration"]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchRemote {
    #[doc = "Default environment ID to use for remote sessions"]
    #[schemars(required)]
    #[serde(
        rename = "defaultEnvironmentId",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub default_environment_id: Option<String>,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchRemote::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchRemote {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["defaultEnvironmentId"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchRemote {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchRemote")
            .field("default_environment_id", &self.default_environment_id)
            .finish_non_exhaustive()
    }
}

#[doc = "Release channel for auto-updates (latest or stable)"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum ConfigPatchAutoUpdatesChannel {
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
pub enum ConfigPatchDisableDeepLinkRegistration {
    #[serde(rename = "disable")]
    Disable,
}

#[doc = "Memory eviction configuration for auto-memory."]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchAutoMemoryEviction {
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
    #[serde(
        flatten,
        serialize_with = "ConfigPatchAutoMemoryEviction::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchAutoMemoryEviction {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["maxFiles", "maxAgeDays", "minRecallCount", "protectionDays"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchAutoMemoryEviction {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchAutoMemoryEviction")
            .field("max_files", &self.max_files)
            .field("max_age_days", &self.max_age_days)
            .field("min_recall_count", &self.min_recall_count)
            .field("protection_days", &self.protection_days)
            .finish_non_exhaustive()
    }
}

#[doc = "Adaptive memory extraction gate configuration."]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchAutoMemoryGate {
    #[doc = "Master switch for the adaptive memory extraction gate."]
    #[schemars(required, extend("default" = true))]
    #[serde(
        rename = "adaptiveGateEnabled",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub adaptive_gate_enabled: Option<bool>,
    #[doc = "Enable extraction on ordinary turns when gate decides. When false, only compact-triggered hard_attempt runs."]
    #[schemars(required, extend("default" = true))]
    #[serde(
        rename = "ordinaryTurnExtractionEnabled",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub ordinary_turn_extraction_enabled: Option<bool>,
    #[doc = "Enable pre-compact hard_attempt extraction. When false, compact falls back to draining in-flight only."]
    #[schemars(required, extend("default" = true))]
    #[serde(
        rename = "compactHardAttemptEnabled",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub compact_hard_attempt_enabled: Option<bool>,
    #[doc = "Cooldown window between ordinary-turn extractions in milliseconds."]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("default" = 600000, "minimum" = 0, "maximum" = 9007199254740991_i64))]
    #[serde(
        rename = "cooldownMs",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub cooldown_ms: Option<i64>,
    #[doc = "Context pressure threshold ratio (totalTokens / autoCompactThreshold) above which the context_pressure signal triggers."]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("default" = 0.65, "minimum" = 0, "maximum" = 1))]
    #[serde(
        rename = "contextPressureRatio",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub context_pressure_ratio: Option<f64>,
    #[doc = "Minimum tool_use count since cursor for the tool_calls_enough signal."]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("default" = 8, "minimum" = 0, "maximum" = 9007199254740991_i64))]
    #[serde(
        rename = "toolCallsBetweenExtractions",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub tool_calls_between_extractions: Option<i64>,
    #[doc = "Maximum wait for compact-triggered hard_attempt extractor to finish in milliseconds. 0 means non-blocking."]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("default" = 0, "minimum" = 0, "maximum" = 9007199254740991_i64))]
    #[serde(
        rename = "compactBarrierTimeoutMs",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub compact_barrier_timeout_ms: Option<i64>,
    #[doc = "Ratio factor for the ordinary-turn mid-tier threshold. normalDeltaTokens = autoCompactThreshold × normalDeltaRatio."]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("default" = 0.1, "minimum" = 0, "maximum" = 1))]
    #[serde(
        rename = "normalDeltaRatio",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub normal_delta_ratio: Option<f64>,
    #[doc = "Ratio factor for the ordinary-turn high-tier threshold. highDeltaTokens = autoCompactThreshold × highDeltaRatio."]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("default" = 0.2, "minimum" = 0, "maximum" = 1))]
    #[serde(
        rename = "highDeltaRatio",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub high_delta_ratio: Option<f64>,
    #[doc = "Absolute upper cap for normalDeltaTokens (autoCompactThreshold × normalDeltaRatio). Prevents large-context models (e.g. 1M) from computing an oversized threshold that rarely triggers extraction. Default 20000 keeps 200K models unchanged."]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("default" = 20000, "minimum" = 0, "maximum" = 9007199254740991_i64))]
    #[serde(
        rename = "normalDeltaTokensCap",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub normal_delta_tokens_cap: Option<i64>,
    #[doc = "Absolute upper cap for highDeltaTokens (autoCompactThreshold × highDeltaRatio). Maintains 1:2 ratio with normalDeltaTokensCap. Default 40000 keeps 200K models unchanged."]
    #[schemars(required, transform = crate::openapi_support::without_number_format, extend("default" = 40000, "minimum" = 0, "maximum" = 9007199254740991_i64))]
    #[serde(
        rename = "highDeltaTokensCap",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub high_delta_tokens_cap: Option<i64>,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchAutoMemoryGate::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchAutoMemoryGate {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &[
                "adaptiveGateEnabled",
                "ordinaryTurnExtractionEnabled",
                "compactHardAttemptEnabled",
                "cooldownMs",
                "contextPressureRatio",
                "toolCallsBetweenExtractions",
                "compactBarrierTimeoutMs",
                "normalDeltaRatio",
                "highDeltaRatio",
                "normalDeltaTokensCap",
                "highDeltaTokensCap",
            ],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchAutoMemoryGate {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchAutoMemoryGate")
            .field("adaptive_gate_enabled", &self.adaptive_gate_enabled)
            .field(
                "ordinary_turn_extraction_enabled",
                &self.ordinary_turn_extraction_enabled,
            )
            .field(
                "compact_hard_attempt_enabled",
                &self.compact_hard_attempt_enabled,
            )
            .field("cooldown_ms", &self.cooldown_ms)
            .field("context_pressure_ratio", &self.context_pressure_ratio)
            .field(
                "tool_calls_between_extractions",
                &self.tool_calls_between_extractions,
            )
            .field(
                "compact_barrier_timeout_ms",
                &self.compact_barrier_timeout_ms,
            )
            .field("normal_delta_ratio", &self.normal_delta_ratio)
            .field("high_delta_ratio", &self.high_delta_ratio)
            .field("normal_delta_tokens_cap", &self.normal_delta_tokens_cap)
            .field("high_delta_tokens_cap", &self.high_delta_tokens_cap)
            .finish_non_exhaustive()
    }
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchComponentCheckVariant2 {
    #[schemars(required, extend("default" = true))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub enabled: Option<bool>,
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
    #[serde(
        flatten,
        serialize_with = "ConfigPatchComponentCheckVariant2::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchComponentCheckVariant2 {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &[
                "enabled",
                "skills",
                "commands",
                "mcpServers",
                "agents",
                "plugins",
            ],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchComponentCheckVariant2 {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchComponentCheckVariant2")
            .field("enabled", &self.enabled)
            .field("skills", &self.skills)
            .field("commands", &self.commands)
            .field("mcp_servers", &self.mcp_servers)
            .field("agents", &self.agents)
            .field("plugins", &self.plugins)
            .finish_non_exhaustive()
    }
}

#[doc = "Control automatic component checking and installation. true=check all, false=skip all, or specify per-type overrides."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(untagged)]
pub enum ConfigPatchComponentCheck {
    Variant1(bool),
    Variant2(ConfigPatchComponentCheckVariant2),
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchSshConfigsItem {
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
    #[serde(
        flatten,
        serialize_with = "ConfigPatchSshConfigsItem::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchSshConfigsItem {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &[
                "id",
                "name",
                "sshHost",
                "sshPort",
                "sshIdentityFile",
                "startDirectory",
            ],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchSshConfigsItem {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchSshConfigsItem")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("ssh_host", &self.ssh_host)
            .field("ssh_port", &self.ssh_port)
            .field("ssh_identity_file", &self.ssh_identity_file)
            .field("start_directory", &self.start_directory)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum ConfigPatchSkillOverridesValue {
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
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchPostCompactRestore {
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
    #[serde(
        flatten,
        serialize_with = "ConfigPatchPostCompactRestore::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchPostCompactRestore {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["ratio", "cap"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchPostCompactRestore {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchPostCompactRestore")
            .field("ratio", &self.ratio)
            .field("cap", &self.cap)
            .finish_non_exhaustive()
    }
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchCommandValue {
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
    #[serde(
        flatten,
        serialize_with = "ConfigPatchCommandValue::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchCommandValue {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["template", "description", "agent", "model", "subtask"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchCommandValue {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchCommandValue")
            .field("template", &self.template)
            .field("description", &self.description)
            .field("agent", &self.agent)
            .field("model", &self.model)
            .field("subtask", &self.subtask)
            .finish_non_exhaustive()
    }
}

#[doc = "Log level"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum ConfigPatchLogLevel {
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
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchWatcher {
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub ignore: Option<Vec<String>>,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchWatcher::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchWatcher {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(fields, &["ignore"], serializer)
    }
}
impl ::std::fmt::Debug for ConfigPatchWatcher {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchWatcher")
            .field("ignore", &self.ignore)
            .finish_non_exhaustive()
    }
}

#[doc = "Share mode"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum ConfigPatchShare {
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
pub enum ConfigPatchAutoupdateVariant2 {
    #[serde(rename = "notify")]
    Notify,
}

#[doc = "Auto-update behavior"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(untagged)]
pub enum ConfigPatchAutoupdate {
    Variant1(bool),
    Variant2(ConfigPatchAutoupdateVariant2),
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::open_properties)]
pub struct ConfigPatchFormatterVariant2Value {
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
        serialize_with = "ConfigPatchFormatterVariant2Value::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchFormatterVariant2Value {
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
impl ::std::fmt::Debug for ConfigPatchFormatterVariant2Value {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchFormatterVariant2Value")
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
pub enum ConfigPatchFormatter {
    Variant1(crate::LiteralBool<false>),
    #[schemars(extend("propertyNames" = {"type":"string"}))]
    Variant2(::std::collections::BTreeMap<String, ConfigPatchFormatterVariant2Value>),
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigPatchLspVariant2ValueVariant1 {
    pub disabled: crate::LiteralBool<true>,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::open_properties)]
pub struct ConfigPatchLspVariant2ValueVariant2 {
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
        serialize_with = "ConfigPatchLspVariant2ValueVariant2::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchLspVariant2ValueVariant2 {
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
impl ::std::fmt::Debug for ConfigPatchLspVariant2ValueVariant2 {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchLspVariant2ValueVariant2")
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
pub enum ConfigPatchLspVariant2Value {
    Variant1(ConfigPatchLspVariant2ValueVariant1),
    #[schemars(transform = crate::openapi_support::open_properties)]
    Variant2(ConfigPatchLspVariant2ValueVariant2),
}

#[doc = "LSP server configuration"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(untagged)]
pub enum ConfigPatchLsp {
    Variant1(crate::LiteralBool<false>),
    #[schemars(extend("propertyNames" = {"type":"string"}))]
    Variant2(::std::collections::BTreeMap<String, ConfigPatchLspVariant2Value>),
}

#[doc = "Compaction settings"]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchCompaction {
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
    #[serde(
        flatten,
        serialize_with = "ConfigPatchCompaction::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchCompaction {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["auto", "prune", "reserved"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchCompaction {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchCompaction")
            .field("auto", &self.auto)
            .field("prune", &self.prune)
            .field("reserved", &self.reserved)
            .finish_non_exhaustive()
    }
}

#[doc = "Experimental features"]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchExperimental {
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
    #[serde(
        flatten,
        serialize_with = "ConfigPatchExperimental::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchExperimental {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &[
                "disable_paste_summary",
                "batch_tool",
                "openTelemetry",
                "primary_tools",
                "continue_loop_on_deny",
                "mcp_timeout",
            ],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchExperimental {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchExperimental")
            .field("disable_paste_summary", &self.disable_paste_summary)
            .field("batch_tool", &self.batch_tool)
            .field("open_telemetry", &self.open_telemetry)
            .field("primary_tools", &self.primary_tools)
            .field("continue_loop_on_deny", &self.continue_loop_on_deny)
            .field("mcp_timeout", &self.mcp_timeout)
            .finish_non_exhaustive()
    }
}

#[doc = "Server runtime configuration"]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchServer {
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
    #[serde(
        flatten,
        serialize_with = "ConfigPatchServer::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchServer {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &[
                "port",
                "hostname",
                "mdns",
                "mdnsDomain",
                "cors",
                "maxActivePrompts",
                "maxActivePromptsPerWorkspace",
            ],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchServer {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchServer")
            .field("port", &self.port)
            .field("hostname", &self.hostname)
            .field("mdns", &self.mdns)
            .field("mdns_domain", &self.mdns_domain)
            .field("cors", &self.cors)
            .field("max_active_prompts", &self.max_active_prompts)
            .field(
                "max_active_prompts_per_workspace",
                &self.max_active_prompts_per_workspace,
            )
            .finish_non_exhaustive()
    }
}
