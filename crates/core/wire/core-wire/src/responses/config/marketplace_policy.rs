#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigInfoStrictKnownMarketplacesItemSettingsSource {
    #[serde(rename = "settings")]
    Settings,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigInfoStrictKnownMarketplacesItemSettingsPluginsItemSourceGitSubdirSource {
    #[serde(rename = "git-subdir")]
    GitSubdir,
}

#[doc = "Plugin located in a subdirectory of a larger repository (monorepo). Only the specified subdirectory is materialized; the rest of the repo is not downloaded."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoStrictKnownMarketplacesItemSettingsPluginsItemSourceGitSubdir {
    pub source: ConfigInfoStrictKnownMarketplacesItemSettingsPluginsItemSourceGitSubdirSource,
    #[doc = "Git repository: GitHub owner/repo shorthand, https://, or git@ URL"]
    pub url: String,
    #[doc = "Subdirectory within the repo containing the plugin (e.g., \"tools/codeagent-plugin\"). Cloned sparsely using partial clone (--filter=tree:0) to minimize bandwidth for monorepos."]
    #[schemars(extend("minLength" = 1))]
    pub path: String,
    #[doc = "Git branch or tag to use (e.g., \"main\", \"v1.0.0\"). Defaults to repository default branch."]
    #[schemars(required)]
    #[serde(
        rename = "ref",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub field_ref: Option<String>,
    #[doc = "Specific commit SHA to use"]
    #[schemars(required, extend("maxLength" = 40, "pattern" = "^[a-f0-9]{40}$"))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub sha: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigInfoStrictKnownMarketplacesItemSettingsPluginsItemSourceGithubSource {
    #[serde(rename = "github")]
    Github,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoStrictKnownMarketplacesItemSettingsPluginsItemSourceGithub {
    pub source: ConfigInfoStrictKnownMarketplacesItemSettingsPluginsItemSourceGithubSource,
    #[doc = "GitHub repository in owner/repo format"]
    pub repo: String,
    #[doc = "Git branch or tag to use (e.g., \"main\", \"v1.0.0\"). Defaults to repository default branch."]
    #[schemars(required)]
    #[serde(
        rename = "ref",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub field_ref: Option<String>,
    #[doc = "Specific commit SHA to use"]
    #[schemars(required, extend("maxLength" = 40, "pattern" = "^[a-f0-9]{40}$"))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub sha: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigInfoStrictKnownMarketplacesItemSettingsPluginsItemSourceUrlSource {
    #[serde(rename = "url")]
    Url,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoStrictKnownMarketplacesItemSettingsPluginsItemSourceUrl {
    pub source: ConfigInfoStrictKnownMarketplacesItemSettingsPluginsItemSourceUrlSource,
    #[doc = "Full git repository URL (https:// or git@)"]
    pub url: String,
    #[doc = "Git branch or tag to use (e.g., \"main\", \"v1.0.0\"). Defaults to repository default branch."]
    #[schemars(required)]
    #[serde(
        rename = "ref",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub field_ref: Option<String>,
    #[doc = "Specific commit SHA to use"]
    #[schemars(required, extend("maxLength" = 40, "pattern" = "^[a-f0-9]{40}$"))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub sha: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigInfoStrictKnownMarketplacesItemSettingsPluginsItemSourcePipSource {
    #[serde(rename = "pip")]
    Pip,
}

#[doc = "Python package as plugin source"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoStrictKnownMarketplacesItemSettingsPluginsItemSourcePip {
    pub source: ConfigInfoStrictKnownMarketplacesItemSettingsPluginsItemSourcePipSource,
    #[doc = "Python package name as it appears on PyPI"]
    pub package: String,
    #[doc = "Version specifier (e.g., ==1.0.0, >=2.0.0, <3.0.0)"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub version: Option<String>,
    #[doc = "Custom PyPI registry URL (defaults to using system default, likely pypi.org)"]
    #[schemars(required, extend("format" = "uri"))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub registry: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigInfoStrictKnownMarketplacesItemSettingsPluginsItemSourceNpmSource {
    #[serde(rename = "npm")]
    Npm,
}

#[doc = "NPM package as plugin source"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoStrictKnownMarketplacesItemSettingsPluginsItemSourceNpm {
    pub source: ConfigInfoStrictKnownMarketplacesItemSettingsPluginsItemSourceNpmSource,
    #[doc = "Package name (or url, or local path, or anything else that can be passed to `npm` as a package)"]
    pub package: String,
    #[doc = "Specific version or version range (e.g., ^1.0.0, ~2.1.0)"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub version: Option<String>,
    #[doc = "Custom NPM registry URL (defaults to using system default, likely npmjs.org)"]
    #[schemars(required, extend("format" = "uri"))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub registry: Option<String>,
}

#[doc = "Where to fetch the plugin from. Must be a remote source — relative paths have no marketplace repository to resolve against."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(untagged)]
pub enum ConfigInfoStrictKnownMarketplacesItemSettingsPluginsItemSource {
    #[schemars(extend("description" = "Plugin located in a subdirectory of a larger repository (monorepo). Only the specified subdirectory is materialized; the rest of the repo is not downloaded."))]
    GitSubdir(ConfigInfoStrictKnownMarketplacesItemSettingsPluginsItemSourceGitSubdir),
    Github(ConfigInfoStrictKnownMarketplacesItemSettingsPluginsItemSourceGithub),
    Url(ConfigInfoStrictKnownMarketplacesItemSettingsPluginsItemSourceUrl),
    #[schemars(extend("description" = "Python package as plugin source"))]
    Pip(ConfigInfoStrictKnownMarketplacesItemSettingsPluginsItemSourcePip),
    #[schemars(extend("description" = "NPM package as plugin source"))]
    Npm(ConfigInfoStrictKnownMarketplacesItemSettingsPluginsItemSourceNpm),
    #[schemars(extend("format" = "starts_with", "pattern" = "^\\.\\/.*", "description" = "Path to the plugin root, relative to the marketplace root (the directory containing .cac-plugin/, not .cac-plugin/ itself)"))]
    RelativePath(String),
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoStrictKnownMarketplacesItemSettingsPluginsItem {
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub strict: Option<bool>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub version: Option<String>,
    #[doc = "Where to fetch the plugin from. Must be a remote source — relative paths have no marketplace repository to resolve against."]
    pub source: ConfigInfoStrictKnownMarketplacesItemSettingsPluginsItemSource,
    #[doc = "Plugin name as it appears in the target repository"]
    #[schemars(extend("minLength" = 1))]
    pub name: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub description: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoStrictKnownMarketplacesItemSettingsOwner {
    #[doc = "Display name of the plugin author or organization"]
    #[schemars(extend("minLength" = 1))]
    pub name: String,
    #[doc = "Website, GitHub profile, or organization URL"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub url: Option<String>,
    #[doc = "Contact email for support or feedback"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub email: Option<String>,
}

#[doc = "Inline marketplace manifest defined directly in settings.json. The reconciler writes a synthetic marketplace.json to the cache; diffMarketplaces detects edits via isEqual on the stored source (the plugins array is inside this object, so edits surface as sourceChanged)."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoStrictKnownMarketplacesItemSettings {
    pub source: ConfigInfoStrictKnownMarketplacesItemSettingsSource,
    #[doc = "Marketplace name. Must match the extraKnownMarketplaces key (enforced); the synthetic manifest is written under this name. Same validation as PluginMarketplaceSchema plus reserved-name rejection — validateOfficialNameSource runs after the disk write, too late to clean up."]
    #[schemars(extend("minLength" = 1))]
    pub name: String,
    #[doc = "Plugin entries declared inline in settings.json"]
    pub plugins: Vec<ConfigInfoStrictKnownMarketplacesItemSettingsPluginsItem>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub owner: Option<ConfigInfoStrictKnownMarketplacesItemSettingsOwner>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigInfoStrictKnownMarketplacesItemUrlSource {
    #[serde(rename = "url")]
    Url,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoStrictKnownMarketplacesItemUrl {
    pub source: ConfigInfoStrictKnownMarketplacesItemUrlSource,
    #[doc = "Direct URL to marketplace.json file"]
    #[schemars(extend("format" = "uri"))]
    pub url: String,
    #[doc = "Custom HTTP headers (e.g., for authentication)"]
    #[schemars(required, extend("propertyNames" = {"type":"string"}))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub headers: Option<::std::collections::BTreeMap<String, String>>,
}
impl ::std::fmt::Debug for ConfigInfoStrictKnownMarketplacesItemUrl {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigInfoStrictKnownMarketplacesItemUrl")
            .field("source", &self.source)
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigInfoStrictKnownMarketplacesItemPathPatternSource {
    #[serde(rename = "pathPattern")]
    PathPattern,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoStrictKnownMarketplacesItemPathPattern {
    pub source: ConfigInfoStrictKnownMarketplacesItemPathPatternSource,
    #[doc = "Regex pattern matched against the .path field of file and directory sources. Use in strictKnownMarketplaces to allow filesystem-based marketplaces alongside hostPattern restrictions for network sources. Use \".*\" to allow all filesystem paths, or a narrower pattern (e.g., \"^/opt/approved/\") to restrict to specific directories."]
    #[serde(rename = "pathPattern")]
    pub path_pattern: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigInfoStrictKnownMarketplacesItemHostPatternSource {
    #[serde(rename = "hostPattern")]
    HostPattern,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoStrictKnownMarketplacesItemHostPattern {
    pub source: ConfigInfoStrictKnownMarketplacesItemHostPatternSource,
    #[doc = "Regex pattern to match the host/domain extracted from any marketplace source type. For github sources, matches against \"github.com\". For git sources (SSH or HTTPS), extracts the hostname from the URL. Use in strictKnownMarketplaces to allow all marketplaces from a specific host (e.g., \"^github\\.mycompany\\.com$\")."]
    #[serde(rename = "hostPattern")]
    pub host_pattern: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigInfoStrictKnownMarketplacesItemGitSource {
    #[serde(rename = "git")]
    Git,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoStrictKnownMarketplacesItemGit {
    pub source: ConfigInfoStrictKnownMarketplacesItemGitSource,
    #[doc = "Full git repository URL"]
    pub url: String,
    #[doc = "Git branch or tag to use (e.g., \"main\", \"v1.0.0\"). Defaults to repository default branch."]
    #[schemars(required)]
    #[serde(
        rename = "ref",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub field_ref: Option<String>,
    #[doc = "Path to marketplace.json within repo (defaults to .cac-plugin/marketplace.json)"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub path: Option<String>,
    #[doc = "Directories to include via git sparse-checkout (cone mode). Use for monorepos where the marketplace lives in a subdirectory. Example: [\".cac-plugin\", \"plugins\"]. If omitted, the full repository is cloned."]
    #[schemars(required)]
    #[serde(
        rename = "sparsePaths",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub sparse_paths: Option<Vec<String>>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigInfoStrictKnownMarketplacesItemGithubSource {
    #[serde(rename = "github")]
    Github,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoStrictKnownMarketplacesItemGithub {
    pub source: ConfigInfoStrictKnownMarketplacesItemGithubSource,
    #[doc = "GitHub repository in owner/repo format"]
    pub repo: String,
    #[doc = "Git branch or tag to use (e.g., \"main\", \"v1.0.0\"). Defaults to repository default branch."]
    #[schemars(required)]
    #[serde(
        rename = "ref",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub field_ref: Option<String>,
    #[doc = "Path to marketplace.json within repo (defaults to .cac-plugin/marketplace.json)"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub path: Option<String>,
    #[doc = "Directories to include via git sparse-checkout (cone mode). Use for monorepos where the marketplace lives in a subdirectory. Example: [\".cac-plugin\", \"plugins\"]. If omitted, the full repository is cloned."]
    #[schemars(required)]
    #[serde(
        rename = "sparsePaths",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub sparse_paths: Option<Vec<String>>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigInfoStrictKnownMarketplacesItemDirectorySource {
    #[serde(rename = "directory")]
    Directory,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoStrictKnownMarketplacesItemDirectory {
    pub source: ConfigInfoStrictKnownMarketplacesItemDirectorySource,
    #[doc = "Local directory containing .cac-plugin/marketplace.json"]
    pub path: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigInfoStrictKnownMarketplacesItemFileSource {
    #[serde(rename = "file")]
    File,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoStrictKnownMarketplacesItemFile {
    pub source: ConfigInfoStrictKnownMarketplacesItemFileSource,
    #[doc = "Local file path to marketplace.json"]
    pub path: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigInfoStrictKnownMarketplacesItemNpmSource {
    #[serde(rename = "npm")]
    Npm,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoStrictKnownMarketplacesItemNpm {
    pub source: ConfigInfoStrictKnownMarketplacesItemNpmSource,
    #[doc = "NPM package containing marketplace.json"]
    pub package: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::exclusive_union)]
#[serde(untagged)]
pub enum ConfigInfoStrictKnownMarketplacesItem {
    #[schemars(extend("description" = "Inline marketplace manifest defined directly in settings.json. The reconciler writes a synthetic marketplace.json to the cache; diffMarketplaces detects edits via isEqual on the stored source (the plugins array is inside this object, so edits surface as sourceChanged)."))]
    Settings(ConfigInfoStrictKnownMarketplacesItemSettings),
    Url(ConfigInfoStrictKnownMarketplacesItemUrl),
    PathPattern(ConfigInfoStrictKnownMarketplacesItemPathPattern),
    HostPattern(ConfigInfoStrictKnownMarketplacesItemHostPattern),
    Git(ConfigInfoStrictKnownMarketplacesItemGit),
    Github(ConfigInfoStrictKnownMarketplacesItemGithub),
    Directory(ConfigInfoStrictKnownMarketplacesItemDirectory),
    File(ConfigInfoStrictKnownMarketplacesItemFile),
    Npm(ConfigInfoStrictKnownMarketplacesItemNpm),
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigInfoBlockedMarketplacesItemSettingsSource {
    #[serde(rename = "settings")]
    Settings,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigInfoBlockedMarketplacesItemSettingsPluginsItemSourceGitSubdirSource {
    #[serde(rename = "git-subdir")]
    GitSubdir,
}

#[doc = "Plugin located in a subdirectory of a larger repository (monorepo). Only the specified subdirectory is materialized; the rest of the repo is not downloaded."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoBlockedMarketplacesItemSettingsPluginsItemSourceGitSubdir {
    pub source: ConfigInfoBlockedMarketplacesItemSettingsPluginsItemSourceGitSubdirSource,
    #[doc = "Git repository: GitHub owner/repo shorthand, https://, or git@ URL"]
    pub url: String,
    #[doc = "Subdirectory within the repo containing the plugin (e.g., \"tools/codeagent-plugin\"). Cloned sparsely using partial clone (--filter=tree:0) to minimize bandwidth for monorepos."]
    #[schemars(extend("minLength" = 1))]
    pub path: String,
    #[doc = "Git branch or tag to use (e.g., \"main\", \"v1.0.0\"). Defaults to repository default branch."]
    #[schemars(required)]
    #[serde(
        rename = "ref",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub field_ref: Option<String>,
    #[doc = "Specific commit SHA to use"]
    #[schemars(required, extend("maxLength" = 40, "pattern" = "^[a-f0-9]{40}$"))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub sha: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigInfoBlockedMarketplacesItemSettingsPluginsItemSourceGithubSource {
    #[serde(rename = "github")]
    Github,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoBlockedMarketplacesItemSettingsPluginsItemSourceGithub {
    pub source: ConfigInfoBlockedMarketplacesItemSettingsPluginsItemSourceGithubSource,
    #[doc = "GitHub repository in owner/repo format"]
    pub repo: String,
    #[doc = "Git branch or tag to use (e.g., \"main\", \"v1.0.0\"). Defaults to repository default branch."]
    #[schemars(required)]
    #[serde(
        rename = "ref",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub field_ref: Option<String>,
    #[doc = "Specific commit SHA to use"]
    #[schemars(required, extend("maxLength" = 40, "pattern" = "^[a-f0-9]{40}$"))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub sha: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigInfoBlockedMarketplacesItemSettingsPluginsItemSourceUrlSource {
    #[serde(rename = "url")]
    Url,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoBlockedMarketplacesItemSettingsPluginsItemSourceUrl {
    pub source: ConfigInfoBlockedMarketplacesItemSettingsPluginsItemSourceUrlSource,
    #[doc = "Full git repository URL (https:// or git@)"]
    pub url: String,
    #[doc = "Git branch or tag to use (e.g., \"main\", \"v1.0.0\"). Defaults to repository default branch."]
    #[schemars(required)]
    #[serde(
        rename = "ref",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub field_ref: Option<String>,
    #[doc = "Specific commit SHA to use"]
    #[schemars(required, extend("maxLength" = 40, "pattern" = "^[a-f0-9]{40}$"))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub sha: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigInfoBlockedMarketplacesItemSettingsPluginsItemSourcePipSource {
    #[serde(rename = "pip")]
    Pip,
}

#[doc = "Python package as plugin source"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoBlockedMarketplacesItemSettingsPluginsItemSourcePip {
    pub source: ConfigInfoBlockedMarketplacesItemSettingsPluginsItemSourcePipSource,
    #[doc = "Python package name as it appears on PyPI"]
    pub package: String,
    #[doc = "Version specifier (e.g., ==1.0.0, >=2.0.0, <3.0.0)"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub version: Option<String>,
    #[doc = "Custom PyPI registry URL (defaults to using system default, likely pypi.org)"]
    #[schemars(required, extend("format" = "uri"))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub registry: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigInfoBlockedMarketplacesItemSettingsPluginsItemSourceNpmSource {
    #[serde(rename = "npm")]
    Npm,
}

#[doc = "NPM package as plugin source"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoBlockedMarketplacesItemSettingsPluginsItemSourceNpm {
    pub source: ConfigInfoBlockedMarketplacesItemSettingsPluginsItemSourceNpmSource,
    #[doc = "Package name (or url, or local path, or anything else that can be passed to `npm` as a package)"]
    pub package: String,
    #[doc = "Specific version or version range (e.g., ^1.0.0, ~2.1.0)"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub version: Option<String>,
    #[doc = "Custom NPM registry URL (defaults to using system default, likely npmjs.org)"]
    #[schemars(required, extend("format" = "uri"))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub registry: Option<String>,
}

#[doc = "Where to fetch the plugin from. Must be a remote source — relative paths have no marketplace repository to resolve against."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(untagged)]
pub enum ConfigInfoBlockedMarketplacesItemSettingsPluginsItemSource {
    #[schemars(extend("description" = "Plugin located in a subdirectory of a larger repository (monorepo). Only the specified subdirectory is materialized; the rest of the repo is not downloaded."))]
    GitSubdir(ConfigInfoBlockedMarketplacesItemSettingsPluginsItemSourceGitSubdir),
    Github(ConfigInfoBlockedMarketplacesItemSettingsPluginsItemSourceGithub),
    Url(ConfigInfoBlockedMarketplacesItemSettingsPluginsItemSourceUrl),
    #[schemars(extend("description" = "Python package as plugin source"))]
    Pip(ConfigInfoBlockedMarketplacesItemSettingsPluginsItemSourcePip),
    #[schemars(extend("description" = "NPM package as plugin source"))]
    Npm(ConfigInfoBlockedMarketplacesItemSettingsPluginsItemSourceNpm),
    #[schemars(extend("format" = "starts_with", "pattern" = "^\\.\\/.*", "description" = "Path to the plugin root, relative to the marketplace root (the directory containing .cac-plugin/, not .cac-plugin/ itself)"))]
    Variant6(String),
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoBlockedMarketplacesItemSettingsPluginsItem {
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub strict: Option<bool>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub version: Option<String>,
    #[doc = "Where to fetch the plugin from. Must be a remote source — relative paths have no marketplace repository to resolve against."]
    pub source: ConfigInfoBlockedMarketplacesItemSettingsPluginsItemSource,
    #[doc = "Plugin name as it appears in the target repository"]
    #[schemars(extend("minLength" = 1))]
    pub name: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub description: Option<String>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoBlockedMarketplacesItemSettingsOwner {
    #[doc = "Display name of the plugin author or organization"]
    #[schemars(extend("minLength" = 1))]
    pub name: String,
    #[doc = "Website, GitHub profile, or organization URL"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub url: Option<String>,
    #[doc = "Contact email for support or feedback"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub email: Option<String>,
}

#[doc = "Inline marketplace manifest defined directly in settings.json. The reconciler writes a synthetic marketplace.json to the cache; diffMarketplaces detects edits via isEqual on the stored source (the plugins array is inside this object, so edits surface as sourceChanged)."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoBlockedMarketplacesItemSettings {
    pub source: ConfigInfoBlockedMarketplacesItemSettingsSource,
    #[doc = "Marketplace name. Must match the extraKnownMarketplaces key (enforced); the synthetic manifest is written under this name. Same validation as PluginMarketplaceSchema plus reserved-name rejection — validateOfficialNameSource runs after the disk write, too late to clean up."]
    #[schemars(extend("minLength" = 1))]
    pub name: String,
    #[doc = "Plugin entries declared inline in settings.json"]
    pub plugins: Vec<ConfigInfoBlockedMarketplacesItemSettingsPluginsItem>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub owner: Option<ConfigInfoBlockedMarketplacesItemSettingsOwner>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigInfoBlockedMarketplacesItemUrlSource {
    #[serde(rename = "url")]
    Url,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoBlockedMarketplacesItemUrl {
    pub source: ConfigInfoBlockedMarketplacesItemUrlSource,
    #[doc = "Direct URL to marketplace.json file"]
    #[schemars(extend("format" = "uri"))]
    pub url: String,
    #[doc = "Custom HTTP headers (e.g., for authentication)"]
    #[schemars(required, extend("propertyNames" = {"type":"string"}))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub headers: Option<::std::collections::BTreeMap<String, String>>,
}
impl ::std::fmt::Debug for ConfigInfoBlockedMarketplacesItemUrl {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigInfoBlockedMarketplacesItemUrl")
            .field("source", &self.source)
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigInfoBlockedMarketplacesItemPathPatternSource {
    #[serde(rename = "pathPattern")]
    PathPattern,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoBlockedMarketplacesItemPathPattern {
    pub source: ConfigInfoBlockedMarketplacesItemPathPatternSource,
    #[doc = "Regex pattern matched against the .path field of file and directory sources. Use in strictKnownMarketplaces to allow filesystem-based marketplaces alongside hostPattern restrictions for network sources. Use \".*\" to allow all filesystem paths, or a narrower pattern (e.g., \"^/opt/approved/\") to restrict to specific directories."]
    #[serde(rename = "pathPattern")]
    pub path_pattern: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigInfoBlockedMarketplacesItemHostPatternSource {
    #[serde(rename = "hostPattern")]
    HostPattern,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoBlockedMarketplacesItemHostPattern {
    pub source: ConfigInfoBlockedMarketplacesItemHostPatternSource,
    #[doc = "Regex pattern to match the host/domain extracted from any marketplace source type. For github sources, matches against \"github.com\". For git sources (SSH or HTTPS), extracts the hostname from the URL. Use in strictKnownMarketplaces to allow all marketplaces from a specific host (e.g., \"^github\\.mycompany\\.com$\")."]
    #[serde(rename = "hostPattern")]
    pub host_pattern: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigInfoBlockedMarketplacesItemGitSource {
    #[serde(rename = "git")]
    Git,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoBlockedMarketplacesItemGit {
    pub source: ConfigInfoBlockedMarketplacesItemGitSource,
    #[doc = "Full git repository URL"]
    pub url: String,
    #[doc = "Git branch or tag to use (e.g., \"main\", \"v1.0.0\"). Defaults to repository default branch."]
    #[schemars(required)]
    #[serde(
        rename = "ref",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub field_ref: Option<String>,
    #[doc = "Path to marketplace.json within repo (defaults to .cac-plugin/marketplace.json)"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub path: Option<String>,
    #[doc = "Directories to include via git sparse-checkout (cone mode). Use for monorepos where the marketplace lives in a subdirectory. Example: [\".cac-plugin\", \"plugins\"]. If omitted, the full repository is cloned."]
    #[schemars(required)]
    #[serde(
        rename = "sparsePaths",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub sparse_paths: Option<Vec<String>>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigInfoBlockedMarketplacesItemGithubSource {
    #[serde(rename = "github")]
    Github,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoBlockedMarketplacesItemGithub {
    pub source: ConfigInfoBlockedMarketplacesItemGithubSource,
    #[doc = "GitHub repository in owner/repo format"]
    pub repo: String,
    #[doc = "Git branch or tag to use (e.g., \"main\", \"v1.0.0\"). Defaults to repository default branch."]
    #[schemars(required)]
    #[serde(
        rename = "ref",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub field_ref: Option<String>,
    #[doc = "Path to marketplace.json within repo (defaults to .cac-plugin/marketplace.json)"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub path: Option<String>,
    #[doc = "Directories to include via git sparse-checkout (cone mode). Use for monorepos where the marketplace lives in a subdirectory. Example: [\".cac-plugin\", \"plugins\"]. If omitted, the full repository is cloned."]
    #[schemars(required)]
    #[serde(
        rename = "sparsePaths",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub sparse_paths: Option<Vec<String>>,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigInfoBlockedMarketplacesItemDirectorySource {
    #[serde(rename = "directory")]
    Directory,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoBlockedMarketplacesItemDirectory {
    pub source: ConfigInfoBlockedMarketplacesItemDirectorySource,
    #[doc = "Local directory containing .cac-plugin/marketplace.json"]
    pub path: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigInfoBlockedMarketplacesItemFileSource {
    #[serde(rename = "file")]
    File,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoBlockedMarketplacesItemFile {
    pub source: ConfigInfoBlockedMarketplacesItemFileSource,
    #[doc = "Local file path to marketplace.json"]
    pub path: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigInfoBlockedMarketplacesItemNpmSource {
    #[serde(rename = "npm")]
    Npm,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
pub struct ConfigInfoBlockedMarketplacesItemNpm {
    pub source: ConfigInfoBlockedMarketplacesItemNpmSource,
    #[doc = "NPM package containing marketplace.json"]
    pub package: String,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::exclusive_union)]
#[serde(untagged)]
pub enum ConfigInfoBlockedMarketplacesItem {
    #[schemars(extend("description" = "Inline marketplace manifest defined directly in settings.json. The reconciler writes a synthetic marketplace.json to the cache; diffMarketplaces detects edits via isEqual on the stored source (the plugins array is inside this object, so edits surface as sourceChanged)."))]
    Settings(ConfigInfoBlockedMarketplacesItemSettings),
    Url(ConfigInfoBlockedMarketplacesItemUrl),
    PathPattern(ConfigInfoBlockedMarketplacesItemPathPattern),
    HostPattern(ConfigInfoBlockedMarketplacesItemHostPattern),
    Git(ConfigInfoBlockedMarketplacesItemGit),
    Github(ConfigInfoBlockedMarketplacesItemGithub),
    Directory(ConfigInfoBlockedMarketplacesItemDirectory),
    File(ConfigInfoBlockedMarketplacesItemFile),
    Npm(ConfigInfoBlockedMarketplacesItemNpm),
}
