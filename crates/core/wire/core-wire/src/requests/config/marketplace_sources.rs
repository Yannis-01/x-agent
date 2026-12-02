#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchExtraKnownMarketplacesValueSourceSettingsSource {
    #[serde(rename = "settings")]
    Settings,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourceGitSubdirSource {
    #[serde(rename = "git-subdir")]
    GitSubdir,
}

#[doc = "Plugin located in a subdirectory of a larger repository (monorepo). Only the specified subdirectory is materialized; the rest of the repo is not downloaded."]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourceGitSubdir {
    pub source:
        ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourceGitSubdirSource,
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
    #[serde(
        flatten,
        serialize_with = "ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourceGitSubdir::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourceGitSubdir {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["source", "url", "path", "ref", "sha"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug
    for ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourceGitSubdir
{
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct(
                "ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourceGitSubdir",
            )
            .field("source", &self.source)
            .field("url", &self.url)
            .field("path", &self.path)
            .field("field_ref", &self.field_ref)
            .field("sha", &self.sha)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourceGithubSource {
    #[serde(rename = "github")]
    Github,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourceGithub {
    pub source: ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourceGithubSource,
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
    #[serde(
        flatten,
        serialize_with = "ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourceGithub::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourceGithub {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["source", "repo", "ref", "sha"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug
    for ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourceGithub
{
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct(
                "ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourceGithub",
            )
            .field("source", &self.source)
            .field("repo", &self.repo)
            .field("field_ref", &self.field_ref)
            .field("sha", &self.sha)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourceUrlSource {
    #[serde(rename = "url")]
    Url,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourceUrl {
    pub source: ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourceUrlSource,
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
    #[serde(
        flatten,
        serialize_with = "ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourceUrl::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourceUrl {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["source", "url", "ref", "sha"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug
    for ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourceUrl
{
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct(
                "ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourceUrl",
            )
            .field("source", &self.source)
            .field("url", &self.url)
            .field("field_ref", &self.field_ref)
            .field("sha", &self.sha)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourcePipSource {
    #[serde(rename = "pip")]
    Pip,
}

#[doc = "Python package as plugin source"]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourcePip {
    pub source: ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourcePipSource,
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
    #[serde(
        flatten,
        serialize_with = "ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourcePip::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourcePip {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["source", "package", "version", "registry"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug
    for ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourcePip
{
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct(
                "ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourcePip",
            )
            .field("source", &self.source)
            .field("package", &self.package)
            .field("version", &self.version)
            .field("registry", &self.registry)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourceNpmSource {
    #[serde(rename = "npm")]
    Npm,
}

#[doc = "NPM package as plugin source"]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourceNpm {
    pub source: ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourceNpmSource,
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
    #[serde(
        flatten,
        serialize_with = "ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourceNpm::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourceNpm {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["source", "package", "version", "registry"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug
    for ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourceNpm
{
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct(
                "ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourceNpm",
            )
            .field("source", &self.source)
            .field("package", &self.package)
            .field("version", &self.version)
            .field("registry", &self.registry)
            .finish_non_exhaustive()
    }
}

#[doc = "Where to fetch the plugin from. Must be a remote source — relative paths have no marketplace repository to resolve against."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(untagged)]
pub enum ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSource {
    #[schemars(extend("description" = "Plugin located in a subdirectory of a larger repository (monorepo). Only the specified subdirectory is materialized; the rest of the repo is not downloaded."))]
    GitSubdir(ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourceGitSubdir),
    Github(ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourceGithub),
    Url(ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourceUrl),
    #[schemars(extend("description" = "Python package as plugin source"))]
    Pip(ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourcePip),
    #[schemars(extend("description" = "NPM package as plugin source"))]
    Npm(ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSourceNpm),
    #[schemars(extend("format" = "starts_with", "pattern" = "^\\.\\/.*", "description" = "Path to the plugin root, relative to the marketplace root (the directory containing .cac-plugin/, not .cac-plugin/ itself)"))]
    RelativePath(String),
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItem {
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
    pub source: ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItemSource,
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
    #[serde(
        flatten,
        serialize_with = "ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItem::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItem {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["strict", "version", "source", "name", "description"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItem {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItem")
            .field("strict", &self.strict)
            .field("version", &self.version)
            .field("source", &self.source)
            .field("name", &self.name)
            .field("description", &self.description)
            .finish_non_exhaustive()
    }
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchExtraKnownMarketplacesValueSourceSettingsOwner {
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
    #[serde(
        flatten,
        serialize_with = "ConfigPatchExtraKnownMarketplacesValueSourceSettingsOwner::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchExtraKnownMarketplacesValueSourceSettingsOwner {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["name", "url", "email"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchExtraKnownMarketplacesValueSourceSettingsOwner {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchExtraKnownMarketplacesValueSourceSettingsOwner")
            .field("name", &self.name)
            .field("url", &self.url)
            .field("email", &self.email)
            .finish_non_exhaustive()
    }
}

#[doc = "Inline marketplace manifest defined directly in settings.json. The reconciler writes a synthetic marketplace.json to the cache; diffMarketplaces detects edits via isEqual on the stored source (the plugins array is inside this object, so edits surface as sourceChanged)."]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchExtraKnownMarketplacesValueSourceSettings {
    pub source: ConfigPatchExtraKnownMarketplacesValueSourceSettingsSource,
    #[doc = "Marketplace name. Must match the extraKnownMarketplaces key (enforced); the synthetic manifest is written under this name. Same validation as PluginMarketplaceSchema plus reserved-name rejection — validateOfficialNameSource runs after the disk write, too late to clean up."]
    #[schemars(extend("minLength" = 1))]
    pub name: String,
    #[doc = "Plugin entries declared inline in settings.json"]
    pub plugins: Vec<ConfigPatchExtraKnownMarketplacesValueSourceSettingsPluginsItem>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub owner: Option<ConfigPatchExtraKnownMarketplacesValueSourceSettingsOwner>,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchExtraKnownMarketplacesValueSourceSettings::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchExtraKnownMarketplacesValueSourceSettings {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["source", "name", "plugins", "owner"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchExtraKnownMarketplacesValueSourceSettings {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchExtraKnownMarketplacesValueSourceSettings")
            .field("source", &self.source)
            .field("name", &self.name)
            .field("plugins", &self.plugins)
            .field("owner", &self.owner)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchExtraKnownMarketplacesValueSourceUrlSource {
    #[serde(rename = "url")]
    Url,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchExtraKnownMarketplacesValueSourceUrl {
    pub source: ConfigPatchExtraKnownMarketplacesValueSourceUrlSource,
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
    #[serde(
        flatten,
        serialize_with = "ConfigPatchExtraKnownMarketplacesValueSourceUrl::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchExtraKnownMarketplacesValueSourceUrl {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["source", "url", "headers"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchExtraKnownMarketplacesValueSourceUrl {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchExtraKnownMarketplacesValueSourceUrl")
            .field("source", &self.source)
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchExtraKnownMarketplacesValueSourcePathPatternSource {
    #[serde(rename = "pathPattern")]
    PathPattern,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchExtraKnownMarketplacesValueSourcePathPattern {
    pub source: ConfigPatchExtraKnownMarketplacesValueSourcePathPatternSource,
    #[doc = "Regex pattern matched against the .path field of file and directory sources. Use in strictKnownMarketplaces to allow filesystem-based marketplaces alongside hostPattern restrictions for network sources. Use \".*\" to allow all filesystem paths, or a narrower pattern (e.g., \"^/opt/approved/\") to restrict to specific directories."]
    #[serde(rename = "pathPattern")]
    pub path_pattern: String,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchExtraKnownMarketplacesValueSourcePathPattern::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchExtraKnownMarketplacesValueSourcePathPattern {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["source", "pathPattern"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchExtraKnownMarketplacesValueSourcePathPattern {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchExtraKnownMarketplacesValueSourcePathPattern")
            .field("source", &self.source)
            .field("path_pattern", &self.path_pattern)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchExtraKnownMarketplacesValueSourceHostPatternSource {
    #[serde(rename = "hostPattern")]
    HostPattern,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchExtraKnownMarketplacesValueSourceHostPattern {
    pub source: ConfigPatchExtraKnownMarketplacesValueSourceHostPatternSource,
    #[doc = "Regex pattern to match the host/domain extracted from any marketplace source type. For github sources, matches against \"github.com\". For git sources (SSH or HTTPS), extracts the hostname from the URL. Use in strictKnownMarketplaces to allow all marketplaces from a specific host (e.g., \"^github\\.mycompany\\.com$\")."]
    #[serde(rename = "hostPattern")]
    pub host_pattern: String,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchExtraKnownMarketplacesValueSourceHostPattern::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchExtraKnownMarketplacesValueSourceHostPattern {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["source", "hostPattern"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchExtraKnownMarketplacesValueSourceHostPattern {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchExtraKnownMarketplacesValueSourceHostPattern")
            .field("source", &self.source)
            .field("host_pattern", &self.host_pattern)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchExtraKnownMarketplacesValueSourceGitSource {
    #[serde(rename = "git")]
    Git,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchExtraKnownMarketplacesValueSourceGit {
    pub source: ConfigPatchExtraKnownMarketplacesValueSourceGitSource,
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
    #[serde(
        flatten,
        serialize_with = "ConfigPatchExtraKnownMarketplacesValueSourceGit::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchExtraKnownMarketplacesValueSourceGit {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["source", "url", "ref", "path", "sparsePaths"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchExtraKnownMarketplacesValueSourceGit {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchExtraKnownMarketplacesValueSourceGit")
            .field("source", &self.source)
            .field("url", &self.url)
            .field("field_ref", &self.field_ref)
            .field("path", &self.path)
            .field("sparse_paths", &self.sparse_paths)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchExtraKnownMarketplacesValueSourceGithubSource {
    #[serde(rename = "github")]
    Github,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchExtraKnownMarketplacesValueSourceGithub {
    pub source: ConfigPatchExtraKnownMarketplacesValueSourceGithubSource,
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
    #[serde(
        flatten,
        serialize_with = "ConfigPatchExtraKnownMarketplacesValueSourceGithub::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchExtraKnownMarketplacesValueSourceGithub {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["source", "repo", "ref", "path", "sparsePaths"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchExtraKnownMarketplacesValueSourceGithub {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchExtraKnownMarketplacesValueSourceGithub")
            .field("source", &self.source)
            .field("repo", &self.repo)
            .field("field_ref", &self.field_ref)
            .field("path", &self.path)
            .field("sparse_paths", &self.sparse_paths)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchExtraKnownMarketplacesValueSourceDirectorySource {
    #[serde(rename = "directory")]
    Directory,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchExtraKnownMarketplacesValueSourceDirectory {
    pub source: ConfigPatchExtraKnownMarketplacesValueSourceDirectorySource,
    #[doc = "Local directory containing .cac-plugin/marketplace.json"]
    pub path: String,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchExtraKnownMarketplacesValueSourceDirectory::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchExtraKnownMarketplacesValueSourceDirectory {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["source", "path"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchExtraKnownMarketplacesValueSourceDirectory {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchExtraKnownMarketplacesValueSourceDirectory")
            .field("source", &self.source)
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchExtraKnownMarketplacesValueSourceFileSource {
    #[serde(rename = "file")]
    File,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchExtraKnownMarketplacesValueSourceFile {
    pub source: ConfigPatchExtraKnownMarketplacesValueSourceFileSource,
    #[doc = "Local file path to marketplace.json"]
    pub path: String,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchExtraKnownMarketplacesValueSourceFile::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchExtraKnownMarketplacesValueSourceFile {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["source", "path"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchExtraKnownMarketplacesValueSourceFile {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchExtraKnownMarketplacesValueSourceFile")
            .field("source", &self.source)
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchExtraKnownMarketplacesValueSourceNpmSource {
    #[serde(rename = "npm")]
    Npm,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchExtraKnownMarketplacesValueSourceNpm {
    pub source: ConfigPatchExtraKnownMarketplacesValueSourceNpmSource,
    #[doc = "NPM package containing marketplace.json"]
    pub package: String,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchExtraKnownMarketplacesValueSourceNpm::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchExtraKnownMarketplacesValueSourceNpm {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["source", "package"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchExtraKnownMarketplacesValueSourceNpm {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchExtraKnownMarketplacesValueSourceNpm")
            .field("source", &self.source)
            .field("package", &self.package)
            .finish_non_exhaustive()
    }
}

#[doc = "Where to fetch the marketplace from"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::exclusive_union)]
#[serde(untagged)]
pub enum ConfigPatchExtraKnownMarketplacesValueSource {
    #[schemars(extend("description" = "Inline marketplace manifest defined directly in settings.json. The reconciler writes a synthetic marketplace.json to the cache; diffMarketplaces detects edits via isEqual on the stored source (the plugins array is inside this object, so edits surface as sourceChanged)."))]
    Settings(ConfigPatchExtraKnownMarketplacesValueSourceSettings),
    Url(ConfigPatchExtraKnownMarketplacesValueSourceUrl),
    PathPattern(ConfigPatchExtraKnownMarketplacesValueSourcePathPattern),
    HostPattern(ConfigPatchExtraKnownMarketplacesValueSourceHostPattern),
    Git(ConfigPatchExtraKnownMarketplacesValueSourceGit),
    Github(ConfigPatchExtraKnownMarketplacesValueSourceGithub),
    Directory(ConfigPatchExtraKnownMarketplacesValueSourceDirectory),
    File(ConfigPatchExtraKnownMarketplacesValueSourceFile),
    Npm(ConfigPatchExtraKnownMarketplacesValueSourceNpm),
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchExtraKnownMarketplacesValue {
    #[doc = "Where to fetch the marketplace from"]
    pub source: ConfigPatchExtraKnownMarketplacesValueSource,
    #[doc = "Local cache path where marketplace manifest is stored (auto-generated if not provided)"]
    #[schemars(required)]
    #[serde(
        rename = "installLocation",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub install_location: Option<String>,
    #[doc = "Whether to automatically update this marketplace and its installed plugins on startup"]
    #[schemars(required)]
    #[serde(
        rename = "autoUpdate",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub auto_update: Option<bool>,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchExtraKnownMarketplacesValue::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchExtraKnownMarketplacesValue {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["source", "installLocation", "autoUpdate"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchExtraKnownMarketplacesValue {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchExtraKnownMarketplacesValue")
            .field("source", &self.source)
            .field("install_location", &self.install_location)
            .field("auto_update", &self.auto_update)
            .finish_non_exhaustive()
    }
}
