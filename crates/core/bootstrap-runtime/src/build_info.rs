//! Compile-time product identity shared by the service and command entry points.

/// Product version reported by the running service and command hosts.
pub const PRODUCT_VERSION: &str = match option_env!("CODEAGENT3_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

/// Version of the installed distribution.
pub fn installed_version() -> &'static str {
    PRODUCT_VERSION
}

/// Source revision of this build, if the packager provided one.
pub fn build_commit() -> Option<&'static str> {
    option_env!("CODEAGENT_BUILD_COMMIT")
        .or(option_env!("CODEAGENT_PR_BUILD_COMMIT"))
        .filter(|s| !s.is_empty())
}

/// Environment variable that carries a child's flag settings document path.
pub const FLAG_SETTINGS_PATH: &str = "CODEAGENT3_FLAG_SETTINGS_PATH";
