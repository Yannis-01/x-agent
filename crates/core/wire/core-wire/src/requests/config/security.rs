#[doc = "Default permission mode when CodeAgent needs access"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum ConfigPatchPermissionsDefaultMode {
    #[serde(rename = "acceptEdits")]
    AcceptEdits,
    #[serde(rename = "bypassPermissions")]
    BypassPermissions,
    #[serde(rename = "default")]
    Default,
    #[serde(rename = "dontAsk")]
    DontAsk,
    #[serde(rename = "plan")]
    Plan,
    #[serde(rename = "auto")]
    Auto,
}

#[doc = "Disable the ability to bypass permission prompts"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum ConfigPatchPermissionsDisableBypassPermissionsMode {
    #[serde(rename = "disable")]
    Disable,
}

#[doc = "Tool usage permissions configuration"]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::open_properties)]
pub struct ConfigPatchPermissions {
    #[doc = "List of permission rules for allowed operations"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub allow: Option<Vec<String>>,
    #[doc = "List of permission rules for denied operations"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub deny: Option<Vec<String>>,
    #[doc = "List of permission rules that should always prompt for confirmation"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub ask: Option<Vec<String>>,
    #[doc = "Default permission mode when CodeAgent needs access"]
    #[schemars(required)]
    #[serde(
        rename = "defaultMode",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub default_mode: Option<ConfigPatchPermissionsDefaultMode>,
    #[doc = "Disable the ability to bypass permission prompts"]
    #[schemars(required)]
    #[serde(
        rename = "disableBypassPermissionsMode",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub disable_bypass_permissions_mode: Option<ConfigPatchPermissionsDisableBypassPermissionsMode>,
    #[doc = "Additional directories to include in the permission scope"]
    #[schemars(required)]
    #[serde(
        rename = "additionalDirectories",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub additional_directories: Option<Vec<String>>,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchPermissions::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchPermissions {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &[
                "allow",
                "deny",
                "ask",
                "defaultMode",
                "disableBypassPermissionsMode",
                "additionalDirectories",
            ],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchPermissions {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchPermissions")
            .field("allow", &self.allow)
            .field("deny", &self.deny)
            .field("ask", &self.ask)
            .field("default_mode", &self.default_mode)
            .field(
                "disable_bypass_permissions_mode",
                &self.disable_bypass_permissions_mode,
            )
            .field("additional_directories", &self.additional_directories)
            .finish_non_exhaustive()
    }
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchAllowedMcpServersItem {
    #[doc = "Name of the MCP server that is users are allowed to configure"]
    #[schemars(required, extend("pattern" = "^[a-zA-Z0-9_-]+$"))]
    #[serde(
        rename = "serverName",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub server_name: Option<String>,
    #[doc = "Types array [command, ...args] to match exactly for allowed stdio servers"]
    #[schemars(required, extend("minItems" = 1))]
    #[serde(
        rename = "serverCommand",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub server_command: Option<Vec<String>>,
    #[doc = "URL pattern with wildcard support (e.g., \"https://*.example.com/*\") for allowed remote MCP servers"]
    #[schemars(required)]
    #[serde(
        rename = "serverUrl",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub server_url: Option<String>,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchAllowedMcpServersItem::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchAllowedMcpServersItem {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["serverName", "serverCommand", "serverUrl"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchAllowedMcpServersItem {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchAllowedMcpServersItem")
            .field("server_name", &self.server_name)
            .field("server_command", &self.server_command)
            .field("server_url", &self.server_url)
            .finish_non_exhaustive()
    }
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchDeniedMcpServersItem {
    #[doc = "Name of the MCP server that is explicitly blocked"]
    #[schemars(required, extend("pattern" = "^[a-zA-Z0-9_-]+$"))]
    #[serde(
        rename = "serverName",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub server_name: Option<String>,
    #[doc = "Types array [command, ...args] to match exactly for blocked stdio servers"]
    #[schemars(required, extend("minItems" = 1))]
    #[serde(
        rename = "serverCommand",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub server_command: Option<Vec<String>>,
    #[doc = "URL pattern with wildcard support (e.g., \"https://*.example.com/*\") for blocked remote MCP servers"]
    #[schemars(required)]
    #[serde(
        rename = "serverUrl",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub server_url: Option<String>,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchDeniedMcpServersItem::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchDeniedMcpServersItem {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["serverName", "serverCommand", "serverUrl"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchDeniedMcpServersItem {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchDeniedMcpServersItem")
            .field("server_name", &self.server_name)
            .field("server_command", &self.server_command)
            .field("server_url", &self.server_url)
            .finish_non_exhaustive()
    }
}

#[doc = "Custom ripgrep configuration for bundled ripgrep support"]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchSandboxRipgrep {
    pub command: String,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub args: Option<Vec<String>>,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchSandboxRipgrep::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchSandboxRipgrep {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["command", "args"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchSandboxRipgrep {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchSandboxRipgrep")
            .field("command", &self.command)
            .field("args", &self.args)
            .finish_non_exhaustive()
    }
}

#[doc = "Windows only: Select the sandbox backend. \"elevated\" uses the full helper/runner path, \"unelevated\" uses the restricted backend, and \"disabled\" turns off the Windows sandbox backend. When unset, the Windows backend defaults to \"disabled\"."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum ConfigPatchSandboxWindowsMode {
    #[serde(rename = "elevated")]
    Elevated,
    #[serde(rename = "unelevated")]
    Unelevated,
    #[serde(rename = "disabled")]
    Disabled,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchSandboxWindows {
    #[doc = "Windows only: Select the sandbox backend. \"elevated\" uses the full helper/runner path, \"unelevated\" uses the restricted backend, and \"disabled\" turns off the Windows sandbox backend. When unset, the Windows backend defaults to \"disabled\"."]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub mode: Option<ConfigPatchSandboxWindowsMode>,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchSandboxWindows::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchSandboxWindows {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(fields, &["mode"], serializer)
    }
}
impl ::std::fmt::Debug for ConfigPatchSandboxWindows {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchSandboxWindows")
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchSandboxFilesystem {
    #[doc = "When true, only allowRead paths from managed settings are used."]
    #[schemars(required)]
    #[serde(
        rename = "allowManagedReadPathsOnly",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub allow_managed_read_paths_only: Option<bool>,
    #[doc = "Paths to re-allow reading within denyRead regions. Takes precedence over denyRead for matching paths."]
    #[schemars(required)]
    #[serde(
        rename = "allowRead",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub allow_read: Option<Vec<String>>,
    #[doc = "Additional paths to deny reading within the sandbox. Merged with paths from Read(...) deny permission rules."]
    #[schemars(required)]
    #[serde(
        rename = "denyRead",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub deny_read: Option<Vec<String>>,
    #[doc = "Additional paths to deny writing within the sandbox. Merged with paths from Edit(...) deny permission rules."]
    #[schemars(required)]
    #[serde(
        rename = "denyWrite",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub deny_write: Option<Vec<String>>,
    #[doc = "Additional paths to allow writing within the sandbox. Merged with paths from Edit(...) allow permission rules."]
    #[schemars(required)]
    #[serde(
        rename = "allowWrite",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub allow_write: Option<Vec<String>>,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchSandboxFilesystem::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchSandboxFilesystem {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &[
                "allowManagedReadPathsOnly",
                "allowRead",
                "denyRead",
                "denyWrite",
                "allowWrite",
            ],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchSandboxFilesystem {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchSandboxFilesystem")
            .field(
                "allow_managed_read_paths_only",
                &self.allow_managed_read_paths_only,
            )
            .field("allow_read", &self.allow_read)
            .field("deny_read", &self.deny_read)
            .field("deny_write", &self.deny_write)
            .field("allow_write", &self.allow_write)
            .finish_non_exhaustive()
    }
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchSandboxNetwork {
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        rename = "httpProxyPort",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub http_proxy_port: Option<f64>,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        rename = "socksProxyPort",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub socks_proxy_port: Option<f64>,
    #[schemars(required)]
    #[serde(
        rename = "allowLocalBinding",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub allow_local_binding: Option<bool>,
    #[doc = "If true, allow all Unix sockets (disables blocking on both platforms)."]
    #[schemars(required)]
    #[serde(
        rename = "allowAllUnixSockets",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub allow_all_unix_sockets: Option<bool>,
    #[doc = "macOS only: Unix socket paths to allow. Ignored on Linux (seccomp cannot filter by path)."]
    #[schemars(required)]
    #[serde(
        rename = "allowUnixSockets",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub allow_unix_sockets: Option<Vec<String>>,
    #[doc = "When true (and set in managed settings), only allowedDomains and WebFetch(domain:...) allow rules from managed settings are respected. User, project, local, and flag settings domains are ignored. Denied domains are still respected from all sources."]
    #[schemars(required)]
    #[serde(
        rename = "allowManagedDomainsOnly",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub allow_managed_domains_only: Option<bool>,
    #[schemars(required)]
    #[serde(
        rename = "allowedDomains",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub allowed_domains: Option<Vec<String>>,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchSandboxNetwork::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchSandboxNetwork {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &[
                "httpProxyPort",
                "socksProxyPort",
                "allowLocalBinding",
                "allowAllUnixSockets",
                "allowUnixSockets",
                "allowManagedDomainsOnly",
                "allowedDomains",
            ],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchSandboxNetwork {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchSandboxNetwork")
            .field("http_proxy_port", &self.http_proxy_port)
            .field("socks_proxy_port", &self.socks_proxy_port)
            .field("allow_local_binding", &self.allow_local_binding)
            .field("allow_all_unix_sockets", &self.allow_all_unix_sockets)
            .field("allow_unix_sockets", &self.allow_unix_sockets)
            .field(
                "allow_managed_domains_only",
                &self.allow_managed_domains_only,
            )
            .field("allowed_domains", &self.allowed_domains)
            .finish_non_exhaustive()
    }
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::open_properties)]
pub struct ConfigPatchSandbox {
    #[doc = "Custom ripgrep configuration for bundled ripgrep support"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub ripgrep: Option<ConfigPatchSandboxRipgrep>,
    #[schemars(required)]
    #[serde(
        rename = "excludedCommands",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub excluded_commands: Option<Vec<String>>,
    #[doc = "macOS only: Allow access to com.apple.trustd.agent in the sandbox. Needed for Go-based CLI tools (gh, gcloud, terraform, etc.) to verify TLS certificates when using httpProxyPort with a MITM proxy and custom CA. **Reduces security** — opens a potential data exfiltration vector through the trustd service. Default: false"]
    #[schemars(required)]
    #[serde(
        rename = "enableWeakerNetworkIsolation",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub enable_weaker_network_isolation: Option<bool>,
    #[schemars(required)]
    #[serde(
        rename = "enableWeakerNestedSandbox",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub enable_weaker_nested_sandbox: Option<bool>,
    #[schemars(required, extend("propertyNames" = {"type":"string"}))]
    #[serde(
        rename = "ignoreViolations",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub ignore_violations: Option<::std::collections::BTreeMap<String, Vec<String>>>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub windows: Option<ConfigPatchSandboxWindows>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub filesystem: Option<ConfigPatchSandboxFilesystem>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub network: Option<ConfigPatchSandboxNetwork>,
    #[doc = "Allow commands to run outside the sandbox via the dangerouslyDisableSandbox parameter. When false (default), the dangerouslyDisableSandbox parameter is completely ignored and all commands must run sandboxed. Set to true to permit the bypass escape hatch."]
    #[schemars(required)]
    #[serde(
        rename = "allowUnsandboxedCommands",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub allow_unsandboxed_commands: Option<bool>,
    #[schemars(required)]
    #[serde(
        rename = "autoAllowBashIfSandboxed",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub auto_allow_bash_if_sandboxed: Option<bool>,
    #[doc = "Exit with an error at startup if sandbox.enabled is true but the sandbox cannot start (missing dependencies, unsupported platform, or platform not in enabledPlatforms). When false (default), a warning is shown and commands run unsandboxed. Intended for managed-settings deployments that require sandboxing as a hard gate."]
    #[schemars(required)]
    #[serde(
        rename = "failIfUnavailable",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub fail_if_unavailable: Option<bool>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub enabled: Option<bool>,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchSandbox::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchSandbox {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &[
                "ripgrep",
                "excludedCommands",
                "enableWeakerNetworkIsolation",
                "enableWeakerNestedSandbox",
                "ignoreViolations",
                "windows",
                "filesystem",
                "network",
                "allowUnsandboxedCommands",
                "autoAllowBashIfSandboxed",
                "failIfUnavailable",
                "enabled",
            ],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchSandbox {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchSandbox")
            .field("ripgrep", &self.ripgrep)
            .field("excluded_commands", &self.excluded_commands)
            .field(
                "enable_weaker_network_isolation",
                &self.enable_weaker_network_isolation,
            )
            .field(
                "enable_weaker_nested_sandbox",
                &self.enable_weaker_nested_sandbox,
            )
            .field("ignore_violations", &self.ignore_violations)
            .field("windows", &self.windows)
            .field("filesystem", &self.filesystem)
            .field("network", &self.network)
            .field(
                "allow_unsandboxed_commands",
                &self.allow_unsandboxed_commands,
            )
            .field(
                "auto_allow_bash_if_sandboxed",
                &self.auto_allow_bash_if_sandboxed,
            )
            .field("fail_if_unavailable", &self.fail_if_unavailable)
            .field("enabled", &self.enabled)
            .finish_non_exhaustive()
    }
}

#[doc = "Sensitive file patterns to protect. Files matching these patterns outside the working directory are restricted."]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchSensitiveFilePatterns {
    #[schemars(required)]
    #[serde(
        rename = "envFiles",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub env_files: Option<Vec<String>>,
    #[schemars(required)]
    #[serde(
        rename = "envDirs",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub env_dirs: Option<Vec<String>>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub keys: Option<Vec<String>>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub system: Option<Vec<String>>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub credentials: Option<Vec<String>>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub network: Option<Vec<String>>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub ssh: Option<Vec<String>>,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchSensitiveFilePatterns::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchSensitiveFilePatterns {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &[
                "envFiles",
                "envDirs",
                "keys",
                "system",
                "credentials",
                "network",
                "ssh",
            ],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchSensitiveFilePatterns {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchSensitiveFilePatterns")
            .field("env_files", &self.env_files)
            .field("env_dirs", &self.env_dirs)
            .field("keys", &self.keys)
            .field("system", &self.system)
            .field("credentials", &self.credentials)
            .field("network", &self.network)
            .field("ssh", &self.ssh)
            .finish_non_exhaustive()
    }
}

#[doc = "Behavior when reading sensitive files outside the working directory. \"deny\" blocks access, \"ask\" prompts the user, \"allow\" permits access. Defaults to \"deny\"."]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
pub enum ConfigPatchSensitiveFileOutsideCwdBehavior {
    #[serde(rename = "deny")]
    Deny,
    #[serde(rename = "ask")]
    Ask,
    #[serde(rename = "allow")]
    Allow,
}

#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchAllowedChannelPluginsItem {
    pub marketplace: String,
    pub plugin: String,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchAllowedChannelPluginsItem::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchAllowedChannelPluginsItem {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &["marketplace", "plugin"],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchAllowedChannelPluginsItem {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchAllowedChannelPluginsItem")
            .field("marketplace", &self.marketplace)
            .field("plugin", &self.plugin)
            .finish_non_exhaustive()
    }
}

#[doc = "Auto mode classifier prompt customization"]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline, transform = crate::openapi_support::implicit_additional_properties)]
pub struct ConfigPatchAutoMode {
    #[doc = "Rules for the auto mode classifier allow section"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub allow: Option<Vec<String>>,
    #[doc = "Rules for the auto mode classifier deny section"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub soft_deny: Option<Vec<String>>,
    #[doc = "Rules for the auto mode classifier hard deny section"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub hard_deny: Option<Vec<String>>,
    #[doc = "Entries for the auto mode classifier environment section"]
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub environment: Option<Vec<String>>,
    #[doc = "Classify all Bash and PowerShell commands through auto mode, even when user allow rules exist"]
    #[schemars(required)]
    #[serde(
        rename = "classifyAllShell",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub classify_all_shell: Option<bool>,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchAutoMode::serialize_additional_properties"
    )]
    pub additional_properties: ::std::collections::BTreeMap<String, ::serde_json::Value>,
}
impl ConfigPatchAutoMode {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ::serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &[
                "allow",
                "soft_deny",
                "hard_deny",
                "environment",
                "classifyAllShell",
            ],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchAutoMode {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchAutoMode")
            .field("allow", &self.allow)
            .field("soft_deny", &self.soft_deny)
            .field("hard_deny", &self.hard_deny)
            .field("environment", &self.environment)
            .field("classify_all_shell", &self.classify_all_shell)
            .finish_non_exhaustive()
    }
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(untagged)]
pub enum ConfigPatchPermissionRead {
    Variant1(String),
    #[schemars(extend("propertyNames" = {"type":"string"}))]
    Variant2(::std::collections::BTreeMap<String, String>),
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(untagged)]
pub enum ConfigPatchPermissionEdit {
    Variant1(String),
    #[schemars(extend("propertyNames" = {"type":"string"}))]
    Variant2(::std::collections::BTreeMap<String, String>),
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(untagged)]
pub enum ConfigPatchPermissionGlob {
    Variant1(String),
    #[schemars(extend("propertyNames" = {"type":"string"}))]
    Variant2(::std::collections::BTreeMap<String, String>),
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(untagged)]
pub enum ConfigPatchPermissionGrep {
    Variant1(String),
    #[schemars(extend("propertyNames" = {"type":"string"}))]
    Variant2(::std::collections::BTreeMap<String, String>),
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(untagged)]
pub enum ConfigPatchPermissionList {
    Variant1(String),
    #[schemars(extend("propertyNames" = {"type":"string"}))]
    Variant2(::std::collections::BTreeMap<String, String>),
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(untagged)]
pub enum ConfigPatchPermissionBash {
    Variant1(String),
    #[schemars(extend("propertyNames" = {"type":"string"}))]
    Variant2(::std::collections::BTreeMap<String, String>),
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(untagged)]
pub enum ConfigPatchPermissionTask {
    Variant1(String),
    #[schemars(extend("propertyNames" = {"type":"string"}))]
    Variant2(::std::collections::BTreeMap<String, String>),
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(untagged)]
pub enum ConfigPatchPermissionLsp {
    Variant1(String),
    #[schemars(extend("propertyNames" = {"type":"string"}))]
    Variant2(::std::collections::BTreeMap<String, String>),
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(untagged)]
pub enum ConfigPatchPermissionSkill {
    Variant1(String),
    #[schemars(extend("propertyNames" = {"type":"string"}))]
    Variant2(::std::collections::BTreeMap<String, String>),
}

#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(inline)]
#[serde(untagged)]
pub enum ConfigPatchPermissionAdditionalProperty {
    Variant1(String),
    #[schemars(extend("propertyNames" = {"type":"string"}))]
    Variant2(::std::collections::BTreeMap<String, String>),
}

#[doc = "Permission sub-schema (opencode compatibility, singular form)"]
#[derive(schemars::JsonSchema, Clone, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
#[schemars(inline)]
pub struct ConfigPatchPermission {
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub read: Option<ConfigPatchPermissionRead>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub edit: Option<ConfigPatchPermissionEdit>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub glob: Option<ConfigPatchPermissionGlob>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub grep: Option<ConfigPatchPermissionGrep>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub list: Option<ConfigPatchPermissionList>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub bash: Option<ConfigPatchPermissionBash>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub task: Option<ConfigPatchPermissionTask>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub todowrite: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub question: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub webfetch: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub websearch: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub codesearch: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub lsp: Option<ConfigPatchPermissionLsp>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub doom_loop: Option<String>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub skill: Option<ConfigPatchPermissionSkill>,
    #[serde(
        flatten,
        serialize_with = "ConfigPatchPermission::serialize_additional_properties"
    )]
    #[schemars(
        with = "::std::collections::BTreeMap<String, ConfigPatchPermissionAdditionalProperty>"
    )]
    pub additional_properties:
        ::std::collections::BTreeMap<String, ConfigPatchPermissionAdditionalProperty>,
}
impl ConfigPatchPermission {
    fn serialize_additional_properties<S: ::serde::Serializer>(
        fields: &::std::collections::BTreeMap<String, ConfigPatchPermissionAdditionalProperty>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::openapi_support::serialize_additional_properties(
            fields,
            &[
                "read",
                "edit",
                "glob",
                "grep",
                "list",
                "bash",
                "task",
                "todowrite",
                "question",
                "webfetch",
                "websearch",
                "codesearch",
                "lsp",
                "doom_loop",
                "skill",
            ],
            serializer,
        )
    }
}
impl ::std::fmt::Debug for ConfigPatchPermission {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        formatter
            .debug_struct("ConfigPatchPermission")
            .field("read", &self.read)
            .field("edit", &self.edit)
            .field("glob", &self.glob)
            .field("grep", &self.grep)
            .field("list", &self.list)
            .field("bash", &self.bash)
            .field("task", &self.task)
            .field("todowrite", &self.todowrite)
            .field("question", &self.question)
            .field("webfetch", &self.webfetch)
            .field("websearch", &self.websearch)
            .field("codesearch", &self.codesearch)
            .field("lsp", &self.lsp)
            .field("doom_loop", &self.doom_loop)
            .field("skill", &self.skill)
            .finish_non_exhaustive()
    }
}
