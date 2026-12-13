//! Collect process-wide settings and attributes for feature evaluation.

use super::{FeatureFlagsConfig, attributes};
use configuration_and_feature_flags_contracts::feature_flags::FeatureAttributes;
use serde_json::Value;
use std::{collections::HashMap, env, sync::OnceLock, time::Duration};

const DEFAULT_REFRESH_INTERVAL: Duration = Duration::from_secs(300);

/// Resolve Core's process overrides, refresh schedule and initial attributes.
pub fn config_from_process(cli_version: &str) -> FeatureFlagsConfig {
    FeatureFlagsConfig {
        provider: None,
        process_overrides: process_overrides().clone(),
        attributes: runtime_attributes(cli_version),
        refresh_interval: env_enabled("FF_ENABLE_AUTO_REFRESH").then_some(DEFAULT_REFRESH_INTERVAL),
    }
}

/// Parse process overrides once. Invalid JSON means no overrides.
fn process_overrides() -> &'static HashMap<String, Value> {
    static PROCESS_OVERRIDES: OnceLock<HashMap<String, Value>> = OnceLock::new();
    PROCESS_OVERRIDES.get_or_init(|| {
        env_value("CODEAGENT3_INTERNAL_FC_OVERRIDES")
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default()
    })
}

fn env_value(name: &str) -> Option<String> {
    crate::env_access::ENVIRONMENT
        .var(name)
        .ok()
        .filter(|value| !value.is_empty())
}

fn env_enabled(name: &str) -> bool {
    env_value(name).is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

fn runtime_attributes(cli_version: &str) -> FeatureAttributes {
    let platform = match env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        platform => platform,
    };
    let arch = match env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "ia32",
        arch => arch,
    };
    let package = match (platform, arch) {
        ("win32", _) => "Windows",
        ("linux", "x64") => "Linux_x64",
        ("linux", "arm64") => "Linux_arm64",
        _ => "",
    };
    let entry = env_value("CODEAGENT3_ENTRYPOINT").unwrap_or_else(|| "cli3.x".into());
    let client = client_type(&entry).to_owned();
    let version = if cli_version.is_empty() {
        option_env!("CODEAGENT_CLI_VERSION")
            .filter(|version| !version.is_empty())
            .unwrap_or("unknown")
    } else {
        cli_version
    };
    [
        (attributes::PLATFORM_ARCH, format!("{platform}-{arch}")),
        (attributes::PACKAGE_TYPE, package.into()),
        (attributes::CLI_VERSION, version.into()),
        (attributes::ENTRY_POINT, entry),
        (attributes::CLIENT_TYPE, client),
        (attributes::W3_ACCOUNT, String::new()),
        (attributes::DEPARTMENT, String::new()),
        (
            attributes::OS_VERSION,
            sysinfo::System::kernel_version().unwrap_or_default(),
        ),
    ]
    .into_iter()
    .map(|(key, value)| (key.into(), Value::from(value)))
    .collect()
}

fn client_type(entry: &str) -> &str {
    if env_enabled("GITHUB_ACTIONS") {
        return "github-action";
    }
    match entry {
        "sdk-ts" => "sdk-typescript",
        "sdk-py" => "sdk-python",
        "sdk-cli" | "claude-vscode" | "local-agent" | "claude-desktop" | "remote" => entry,
        _ if env_value("CODEAGENT3_SESSION_ACCESS_TOKEN").is_some()
            || env_value("CODEAGENT3_WEBSOCKET_AUTH_FILE_DESCRIPTOR").is_some() =>
        {
            "remote"
        }
        _ => "cli",
    }
}
