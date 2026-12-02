#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchStrictKnownMarketplacesItemSettingsSource {
    #[serde(rename = "settings")]
    Settings,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourceGitSubdirSource {
    #[serde(rename = "git-subdir")]
    GitSubdir,
}

#[doc = "Plugin located in a subdirectory of a larger repository (monorepo). Only the specified subdirectory is materialized; the rest of the repo is not downloaded."]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourceGitSubdir {
    pub source: ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourceGitSubdirSource,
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
        serialize_with = "ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourceGitSubdir::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourceGitSubdir {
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
    for ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourceGitSubdir
{
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct(
                "ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourceGitSubdir",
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
pub enum ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourceGithubSource {
    #[serde(rename = "github")]
    Github,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourceGithub {
    pub source: ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourceGithubSource,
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
        serialize_with = "ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourceGithub::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourceGithub {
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
impl ::std::fmt::Debug for ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourceGithub {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourceGithub")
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
pub enum ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourceUrlSource {
    #[serde(rename = "url")]
    Url,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourceUrl {
    pub source: ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourceUrlSource,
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
        serialize_with = "ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourceUrl::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourceUrl {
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
impl ::std::fmt::Debug for ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourceUrl {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourceUrl")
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
pub enum ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourcePipSource {
    #[serde(rename = "pip")]
    Pip,
}

#[doc = "Python package as plugin source"]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourcePip {
    pub source: ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourcePipSource,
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
        serialize_with = "ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourcePip::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourcePip {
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
impl ::std::fmt::Debug for ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourcePip {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourcePip")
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
pub enum ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourceNpmSource {
    #[serde(rename = "npm")]
    Npm,
}

#[doc = "NPM package as plugin source"]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourceNpm {
    pub source: ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourceNpmSource,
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
        serialize_with = "ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourceNpm::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourceNpm {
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
impl ::std::fmt::Debug for ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourceNpm {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourceNpm")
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
pub enum ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSource {
    #[schemars(extend("description" = "Plugin located in a subdirectory of a larger repository (monorepo). Only the specified subdirectory is materialized; the rest of the repo is not downloaded."))]
    GitSubdir(ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourceGitSubdir),
    Github(ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourceGithub),
    Url(ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourceUrl),
    #[schemars(extend("description" = "Python package as plugin source"))]
    Pip(ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourcePip),
    #[schemars(extend("description" = "NPM package as plugin source"))]
    Npm(ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSourceNpm),
    #[schemars(extend("format" = "starts_with", "pattern" = "^\\.\\/.*", "description" = "Path to the plugin root, relative to the marketplace root (the directory containing .cac-plugin/, not .cac-plugin/ itself)"))]
    RelativePath(String),
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItem {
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
    pub source: ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItemSource,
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
        serialize_with = "ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItem::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItem {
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
impl ::std::fmt::Debug for ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItem {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItem")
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
pub struct ConfigPatchStrictKnownMarketplacesItemSettingsOwner {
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
        serialize_with = "ConfigPatchStrictKnownMarketplacesItemSettingsOwner::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchStrictKnownMarketplacesItemSettingsOwner {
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
impl ::std::fmt::Debug for ConfigPatchStrictKnownMarketplacesItemSettingsOwner {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchStrictKnownMarketplacesItemSettingsOwner")
            .field("name", &self.name)
            .field("url", &self.url)
            .field("email", &self.email)
            .finish_non_exhaustive()
    }
}

#[doc = "Inline marketplace manifest defined directly in settings.json. The reconciler writes a synthetic marketplace.json to the cache; diffMarketplaces detects edits via isEqual on the stored source (the plugins array is inside this object, so edits surface as sourceChanged)."]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchStrictKnownMarketplacesItemSettings {
    pub source: ConfigPatchStrictKnownMarketplacesItemSettingsSource,
    #[doc = "Marketplace name. Must match the extraKnownMarketplaces key (enforced); the synthetic manifest is written under this name. Same validation as PluginMarketplaceSchema plus reserved-name rejection — validateOfficialNameSource runs after the disk write, too late to clean up."]
    #[schemars(extend("minLength" = 1))]
    pub name: String,
    #[doc = "Plugin entries declared inline in settings.json"]
    pub plugins: Vec<ConfigPatchStrictKnownMarketplacesItemSettingsPluginsItem>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub owner: Option<ConfigPatchStrictKnownMarketplacesItemSettingsOwner>,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchStrictKnownMarketplacesItemSettings::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchStrictKnownMarketplacesItemSettings {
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
impl ::std::fmt::Debug for ConfigPatchStrictKnownMarketplacesItemSettings {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchStrictKnownMarketplacesItemSettings")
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
pub enum ConfigPatchStrictKnownMarketplacesItemUrlSource {
    #[serde(rename = "url")]
    Url,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchStrictKnownMarketplacesItemUrl {
    pub source: ConfigPatchStrictKnownMarketplacesItemUrlSource,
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
        serialize_with = "ConfigPatchStrictKnownMarketplacesItemUrl::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchStrictKnownMarketplacesItemUrl {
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
impl ::std::fmt::Debug for ConfigPatchStrictKnownMarketplacesItemUrl {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchStrictKnownMarketplacesItemUrl")
            .field("source", &self.source)
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchStrictKnownMarketplacesItemPathPatternSource {
    #[serde(rename = "pathPattern")]
    PathPattern,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchStrictKnownMarketplacesItemPathPattern {
    pub source: ConfigPatchStrictKnownMarketplacesItemPathPatternSource,
    #[doc = "Regex pattern matched against the .path field of file and directory sources. Use in strictKnownMarketplaces to allow filesystem-based marketplaces alongside hostPattern restrictions for network sources. Use \".*\" to allow all filesystem paths, or a narrower pattern (e.g., \"^/opt/approved/\") to restrict to specific directories."]
    #[serde(rename = "pathPattern")]
    pub path_pattern: String,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchStrictKnownMarketplacesItemPathPattern::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchStrictKnownMarketplacesItemPathPattern {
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
impl ::std::fmt::Debug for ConfigPatchStrictKnownMarketplacesItemPathPattern {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchStrictKnownMarketplacesItemPathPattern")
            .field("source", &self.source)
            .field("path_pattern", &self.path_pattern)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchStrictKnownMarketplacesItemHostPatternSource {
    #[serde(rename = "hostPattern")]
    HostPattern,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchStrictKnownMarketplacesItemHostPattern {
    pub source: ConfigPatchStrictKnownMarketplacesItemHostPatternSource,
    #[doc = "Regex pattern to match the host/domain extracted from any marketplace source type. For github sources, matches against \"github.com\". For git sources (SSH or HTTPS), extracts the hostname from the URL. Use in strictKnownMarketplaces to allow all marketplaces from a specific host (e.g., \"^github\\.mycompany\\.com$\")."]
    #[serde(rename = "hostPattern")]
    pub host_pattern: String,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchStrictKnownMarketplacesItemHostPattern::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchStrictKnownMarketplacesItemHostPattern {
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
impl ::std::fmt::Debug for ConfigPatchStrictKnownMarketplacesItemHostPattern {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchStrictKnownMarketplacesItemHostPattern")
            .field("source", &self.source)
            .field("host_pattern", &self.host_pattern)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchStrictKnownMarketplacesItemGitSource {
    #[serde(rename = "git")]
    Git,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchStrictKnownMarketplacesItemGit {
    pub source: ConfigPatchStrictKnownMarketplacesItemGitSource,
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
        serialize_with = "ConfigPatchStrictKnownMarketplacesItemGit::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchStrictKnownMarketplacesItemGit {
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
impl ::std::fmt::Debug for ConfigPatchStrictKnownMarketplacesItemGit {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchStrictKnownMarketplacesItemGit")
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
pub enum ConfigPatchStrictKnownMarketplacesItemGithubSource {
    #[serde(rename = "github")]
    Github,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchStrictKnownMarketplacesItemGithub {
    pub source: ConfigPatchStrictKnownMarketplacesItemGithubSource,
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
        serialize_with = "ConfigPatchStrictKnownMarketplacesItemGithub::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchStrictKnownMarketplacesItemGithub {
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
impl ::std::fmt::Debug for ConfigPatchStrictKnownMarketplacesItemGithub {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchStrictKnownMarketplacesItemGithub")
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
pub enum ConfigPatchStrictKnownMarketplacesItemDirectorySource {
    #[serde(rename = "directory")]
    Directory,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchStrictKnownMarketplacesItemDirectory {
    pub source: ConfigPatchStrictKnownMarketplacesItemDirectorySource,
    #[doc = "Local directory containing .cac-plugin/marketplace.json"]
    pub path: String,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchStrictKnownMarketplacesItemDirectory::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchStrictKnownMarketplacesItemDirectory {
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
impl ::std::fmt::Debug for ConfigPatchStrictKnownMarketplacesItemDirectory {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchStrictKnownMarketplacesItemDirectory")
            .field("source", &self.source)
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchStrictKnownMarketplacesItemFileSource {
    #[serde(rename = "file")]
    File,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchStrictKnownMarketplacesItemFile {
    pub source: ConfigPatchStrictKnownMarketplacesItemFileSource,
    #[doc = "Local file path to marketplace.json"]
    pub path: String,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchStrictKnownMarketplacesItemFile::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchStrictKnownMarketplacesItemFile {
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
impl ::std::fmt::Debug for ConfigPatchStrictKnownMarketplacesItemFile {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchStrictKnownMarketplacesItemFile")
            .field("source", &self.source)
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchStrictKnownMarketplacesItemNpmSource {
    #[serde(rename = "npm")]
    Npm,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchStrictKnownMarketplacesItemNpm {
    pub source: ConfigPatchStrictKnownMarketplacesItemNpmSource,
    #[doc = "NPM package containing marketplace.json"]
    pub package: String,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchStrictKnownMarketplacesItemNpm::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchStrictKnownMarketplacesItemNpm {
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
impl ::std::fmt::Debug for ConfigPatchStrictKnownMarketplacesItemNpm {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchStrictKnownMarketplacesItemNpm")
            .field("source", &self.source)
            .field("package", &self.package)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::exclusive_union)]
#[serde(untagged)]
pub enum ConfigPatchStrictKnownMarketplacesItem {
    #[schemars(extend("description" = "Inline marketplace manifest defined directly in settings.json. The reconciler writes a synthetic marketplace.json to the cache; diffMarketplaces detects edits via isEqual on the stored source (the plugins array is inside this object, so edits surface as sourceChanged)."))]
    Settings(ConfigPatchStrictKnownMarketplacesItemSettings),
    Url(ConfigPatchStrictKnownMarketplacesItemUrl),
    PathPattern(ConfigPatchStrictKnownMarketplacesItemPathPattern),
    HostPattern(ConfigPatchStrictKnownMarketplacesItemHostPattern),
    Git(ConfigPatchStrictKnownMarketplacesItemGit),
    Github(ConfigPatchStrictKnownMarketplacesItemGithub),
    Directory(ConfigPatchStrictKnownMarketplacesItemDirectory),
    File(ConfigPatchStrictKnownMarketplacesItemFile),
    Npm(ConfigPatchStrictKnownMarketplacesItemNpm),
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchBlockedMarketplacesItemSettingsSource {
    #[serde(rename = "settings")]
    Settings,
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourceGitSubdirSource {
    #[serde(rename = "git-subdir")]
    GitSubdir,
}

#[doc = "Plugin located in a subdirectory of a larger repository (monorepo). Only the specified subdirectory is materialized; the rest of the repo is not downloaded."]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourceGitSubdir {
    pub source: ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourceGitSubdirSource,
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
        serialize_with = "ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourceGitSubdir::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourceGitSubdir {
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
impl ::std::fmt::Debug for ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourceGitSubdir {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourceGitSubdir")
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
pub enum ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourceGithubSource {
    #[serde(rename = "github")]
    Github,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourceGithub {
    pub source: ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourceGithubSource,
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
        serialize_with = "ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourceGithub::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourceGithub {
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
impl ::std::fmt::Debug for ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourceGithub {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourceGithub")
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
pub enum ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourceUrlSource {
    #[serde(rename = "url")]
    Url,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourceUrl {
    pub source: ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourceUrlSource,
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
        serialize_with = "ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourceUrl::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourceUrl {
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
impl ::std::fmt::Debug for ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourceUrl {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourceUrl")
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
pub enum ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourcePipSource {
    #[serde(rename = "pip")]
    Pip,
}

#[doc = "Python package as plugin source"]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourcePip {
    pub source: ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourcePipSource,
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
        serialize_with = "ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourcePip::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourcePip {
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
impl ::std::fmt::Debug for ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourcePip {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourcePip")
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
pub enum ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourceNpmSource {
    #[serde(rename = "npm")]
    Npm,
}

#[doc = "NPM package as plugin source"]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourceNpm {
    pub source: ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourceNpmSource,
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
        serialize_with = "ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourceNpm::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourceNpm {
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
impl ::std::fmt::Debug for ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourceNpm {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourceNpm")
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
pub enum ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSource {
    #[schemars(extend("description" = "Plugin located in a subdirectory of a larger repository (monorepo). Only the specified subdirectory is materialized; the rest of the repo is not downloaded."))]
    GitSubdir(ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourceGitSubdir),
    Github(ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourceGithub),
    Url(ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourceUrl),
    #[schemars(extend("description" = "Python package as plugin source"))]
    Pip(ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourcePip),
    #[schemars(extend("description" = "NPM package as plugin source"))]
    Npm(ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSourceNpm),
    #[schemars(extend("format" = "starts_with", "pattern" = "^\\.\\/.*", "description" = "Path to the plugin root, relative to the marketplace root (the directory containing .cac-plugin/, not .cac-plugin/ itself)"))]
    Variant6(String),
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchBlockedMarketplacesItemSettingsPluginsItem {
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
    pub source: ConfigPatchBlockedMarketplacesItemSettingsPluginsItemSource,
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
        serialize_with = "ConfigPatchBlockedMarketplacesItemSettingsPluginsItem::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchBlockedMarketplacesItemSettingsPluginsItem {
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
impl ::std::fmt::Debug for ConfigPatchBlockedMarketplacesItemSettingsPluginsItem {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchBlockedMarketplacesItemSettingsPluginsItem")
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
pub struct ConfigPatchBlockedMarketplacesItemSettingsOwner {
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
        serialize_with = "ConfigPatchBlockedMarketplacesItemSettingsOwner::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchBlockedMarketplacesItemSettingsOwner {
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
impl ::std::fmt::Debug for ConfigPatchBlockedMarketplacesItemSettingsOwner {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchBlockedMarketplacesItemSettingsOwner")
            .field("name", &self.name)
            .field("url", &self.url)
            .field("email", &self.email)
            .finish_non_exhaustive()
    }
}

#[doc = "Inline marketplace manifest defined directly in settings.json. The reconciler writes a synthetic marketplace.json to the cache; diffMarketplaces detects edits via isEqual on the stored source (the plugins array is inside this object, so edits surface as sourceChanged)."]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchBlockedMarketplacesItemSettings {
    pub source: ConfigPatchBlockedMarketplacesItemSettingsSource,
    #[doc = "Marketplace name. Must match the extraKnownMarketplaces key (enforced); the synthetic manifest is written under this name. Same validation as PluginMarketplaceSchema plus reserved-name rejection — validateOfficialNameSource runs after the disk write, too late to clean up."]
    #[schemars(extend("minLength" = 1))]
    pub name: String,
    #[doc = "Plugin entries declared inline in settings.json"]
    pub plugins: Vec<ConfigPatchBlockedMarketplacesItemSettingsPluginsItem>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub owner: Option<ConfigPatchBlockedMarketplacesItemSettingsOwner>,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchBlockedMarketplacesItemSettings::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchBlockedMarketplacesItemSettings {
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
impl ::std::fmt::Debug for ConfigPatchBlockedMarketplacesItemSettings {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchBlockedMarketplacesItemSettings")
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
pub enum ConfigPatchBlockedMarketplacesItemUrlSource {
    #[serde(rename = "url")]
    Url,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchBlockedMarketplacesItemUrl {
    pub source: ConfigPatchBlockedMarketplacesItemUrlSource,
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
        serialize_with = "ConfigPatchBlockedMarketplacesItemUrl::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchBlockedMarketplacesItemUrl {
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
impl ::std::fmt::Debug for ConfigPatchBlockedMarketplacesItemUrl {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchBlockedMarketplacesItemUrl")
            .field("source", &self.source)
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchBlockedMarketplacesItemPathPatternSource {
    #[serde(rename = "pathPattern")]
    PathPattern,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchBlockedMarketplacesItemPathPattern {
    pub source: ConfigPatchBlockedMarketplacesItemPathPatternSource,
    #[doc = "Regex pattern matched against the .path field of file and directory sources. Use in strictKnownMarketplaces to allow filesystem-based marketplaces alongside hostPattern restrictions for network sources. Use \".*\" to allow all filesystem paths, or a narrower pattern (e.g., \"^/opt/approved/\") to restrict to specific directories."]
    #[serde(rename = "pathPattern")]
    pub path_pattern: String,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchBlockedMarketplacesItemPathPattern::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchBlockedMarketplacesItemPathPattern {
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
impl ::std::fmt::Debug for ConfigPatchBlockedMarketplacesItemPathPattern {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchBlockedMarketplacesItemPathPattern")
            .field("source", &self.source)
            .field("path_pattern", &self.path_pattern)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchBlockedMarketplacesItemHostPatternSource {
    #[serde(rename = "hostPattern")]
    HostPattern,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchBlockedMarketplacesItemHostPattern {
    pub source: ConfigPatchBlockedMarketplacesItemHostPatternSource,
    #[doc = "Regex pattern to match the host/domain extracted from any marketplace source type. For github sources, matches against \"github.com\". For git sources (SSH or HTTPS), extracts the hostname from the URL. Use in strictKnownMarketplaces to allow all marketplaces from a specific host (e.g., \"^github\\.mycompany\\.com$\")."]
    #[serde(rename = "hostPattern")]
    pub host_pattern: String,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchBlockedMarketplacesItemHostPattern::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchBlockedMarketplacesItemHostPattern {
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
impl ::std::fmt::Debug for ConfigPatchBlockedMarketplacesItemHostPattern {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchBlockedMarketplacesItemHostPattern")
            .field("source", &self.source)
            .field("host_pattern", &self.host_pattern)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchBlockedMarketplacesItemGitSource {
    #[serde(rename = "git")]
    Git,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchBlockedMarketplacesItemGit {
    pub source: ConfigPatchBlockedMarketplacesItemGitSource,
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
        serialize_with = "ConfigPatchBlockedMarketplacesItemGit::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchBlockedMarketplacesItemGit {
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
impl ::std::fmt::Debug for ConfigPatchBlockedMarketplacesItemGit {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchBlockedMarketplacesItemGit")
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
pub enum ConfigPatchBlockedMarketplacesItemGithubSource {
    #[serde(rename = "github")]
    Github,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchBlockedMarketplacesItemGithub {
    pub source: ConfigPatchBlockedMarketplacesItemGithubSource,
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
        serialize_with = "ConfigPatchBlockedMarketplacesItemGithub::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchBlockedMarketplacesItemGithub {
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
impl ::std::fmt::Debug for ConfigPatchBlockedMarketplacesItemGithub {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchBlockedMarketplacesItemGithub")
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
pub enum ConfigPatchBlockedMarketplacesItemDirectorySource {
    #[serde(rename = "directory")]
    Directory,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchBlockedMarketplacesItemDirectory {
    pub source: ConfigPatchBlockedMarketplacesItemDirectorySource,
    #[doc = "Local directory containing .cac-plugin/marketplace.json"]
    pub path: String,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchBlockedMarketplacesItemDirectory::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchBlockedMarketplacesItemDirectory {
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
impl ::std::fmt::Debug for ConfigPatchBlockedMarketplacesItemDirectory {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchBlockedMarketplacesItemDirectory")
            .field("source", &self.source)
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchBlockedMarketplacesItemFileSource {
    #[serde(rename = "file")]
    File,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchBlockedMarketplacesItemFile {
    pub source: ConfigPatchBlockedMarketplacesItemFileSource,
    #[doc = "Local file path to marketplace.json"]
    pub path: String,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchBlockedMarketplacesItemFile::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchBlockedMarketplacesItemFile {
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
impl ::std::fmt::Debug for ConfigPatchBlockedMarketplacesItemFile {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchBlockedMarketplacesItemFile")
            .field("source", &self.source)
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::singleton_const)]
pub enum ConfigPatchBlockedMarketplacesItemNpmSource {
    #[serde(rename = "npm")]
    Npm,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchBlockedMarketplacesItemNpm {
    pub source: ConfigPatchBlockedMarketplacesItemNpmSource,
    #[doc = "NPM package containing marketplace.json"]
    pub package: String,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchBlockedMarketplacesItemNpm::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchBlockedMarketplacesItemNpm {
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
impl ::std::fmt::Debug for ConfigPatchBlockedMarketplacesItemNpm {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchBlockedMarketplacesItemNpm")
            .field("source", &self.source)
            .field("package", &self.package)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline, transform = crate::openapi_support::exclusive_union)]
#[serde(untagged)]
pub enum ConfigPatchBlockedMarketplacesItem {
    #[schemars(extend("description" = "Inline marketplace manifest defined directly in settings.json. The reconciler writes a synthetic marketplace.json to the cache; diffMarketplaces detects edits via isEqual on the stored source (the plugins array is inside this object, so edits surface as sourceChanged)."))]
    Settings(ConfigPatchBlockedMarketplacesItemSettings),
    Url(ConfigPatchBlockedMarketplacesItemUrl),
    PathPattern(ConfigPatchBlockedMarketplacesItemPathPattern),
    HostPattern(ConfigPatchBlockedMarketplacesItemHostPattern),
    Git(ConfigPatchBlockedMarketplacesItemGit),
    Github(ConfigPatchBlockedMarketplacesItemGithub),
    Directory(ConfigPatchBlockedMarketplacesItemDirectory),
    File(ConfigPatchBlockedMarketplacesItemFile),
    Npm(ConfigPatchBlockedMarketplacesItemNpm),
}
