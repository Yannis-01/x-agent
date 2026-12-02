//! Translate process configuration and the FlagHub binding at the integration boundary.

use super::{FeatureFlagsConfig, FlagHubSdk, LOG_TARGET, RefreshFuture};
use codeagent_flaghub_sdk::{Client, EvalSource, attribute_registry, default_cache_path};
use core_contracts::{
    feature_flags::{FeatureAttributes, FeatureEvaluation, FeatureSource, FeatureValueType},
    identity::AccountIdentity,
};
use serde_json::Value;
use std::{
    collections::HashMap,
    env,
    path::PathBuf,
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio::sync::watch;

const DEFAULT_REFRESH_INTERVAL: Duration = Duration::from_secs(300);

#[derive(Clone, Copy, Default)]
/// host flavour reported as the `client_type` attribute.
pub enum ClientType {
    #[default]
    /// the interactive terminal client.
    Cli,
    /// the headless SDK client.
    SdkCli,
}

#[derive(Default)]
/// process level inputs; environment variables fill the gaps.
pub struct ProcessOptions {
    /// enterprise backend address, overridden by `FF_API_BASE_URL`.
    pub enterprise_base_url: Option<String>,
    /// project credential, overridden by `FF_SDK_KEY`.
    pub sdk_key: Option<String>,
    /// shared cache file; `None` selects the default path.
    pub cache_path: Option<PathBuf>,
    /// Explicit polling interval. Zero disables polling; `None` uses `FF_ENABLE_AUTO_REFRESH`.
    pub refresh_interval: Option<Duration>,
    /// host flavour reported as the `client_type` attribute.
    pub client_type: ClientType,
    /// Host release version reported as the `cli_version` attribute; "unknown" when absent.
    pub cli_version: Option<String>,
}

/// resolve the backend binding and runtime attributes for this process.
pub fn config_from_process(options: ProcessOptions) -> FeatureFlagsConfig {
    let base_url = env_value("FF_API_BASE_URL")
        .or_else(|| nonempty(options.enterprise_base_url))
        .or_else(|| env_value("ENTERPRISE_API_BASE_URL"))
        .or_else(|| nonempty(option_env!("ENTERPRISE_API_BASE_URL").map(str::to_owned)));
    let sdk_key = nonempty(options.sdk_key)
        .or_else(|| env_value("FF_SDK_KEY"))
        .or_else(|| nonempty(option_env!("FF_SDK_KEY").map(str::to_owned)));
    let cache = options.cache_path.or_else(default_cache_path);
    let client = Client::new(base_url.as_deref(), sdk_key.as_deref(), cache.clone())
        .unwrap_or_else(|error| {
            tracing::warn!(target: LOG_TARGET, %error, "[FeatureFlagSDK] init failed, using local cache: {error}");
            Client::offline(cache)
        });
    FeatureFlagsConfig {
        provider: Some(Arc::new(Binding(client))),
        process_overrides: process_overrides().clone(),
        attributes: runtime_attributes(options.client_type, options.cli_version),
        refresh_interval: options
            .refresh_interval
            .or_else(|| env_enabled("FF_ENABLE_AUTO_REFRESH").then_some(DEFAULT_REFRESH_INTERVAL))
            .filter(|interval| !interval.is_zero()),
    }
}

/// process overrides from `CODEAGENT3_INTERNAL_FC_OVERRIDES`, parsed once; invalid JSON means none.
pub fn process_overrides() -> &'static HashMap<String, Value> {
    static PROCESS_OVERRIDES: OnceLock<HashMap<String, Value>> = OnceLock::new();
    PROCESS_OVERRIDES.get_or_init(|| {
        env_value("CODEAGENT3_INTERNAL_FC_OVERRIDES")
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default()
    })
}

fn env_value(name: &str) -> Option<String> {
    nonempty(env::var(name).ok())
}

fn env_enabled(name: &str) -> bool {
    env_value(name).is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

fn nonempty(value: Option<String>) -> Option<String> {
    value.filter(|value| !value.is_empty())
}

fn runtime_attributes(
    default_client: ClientType,
    cli_version: Option<String>,
) -> FeatureAttributes {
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
    let client = client_type(&entry, default_client).to_owned();
    let version = nonempty(cli_version)
        .or_else(|| nonempty(option_env!("CODEAGENT_CLI_VERSION").map(str::to_owned)))
        .unwrap_or_else(|| "unknown".into());
    [
        (
            attribute_registry::PLATFORM_ARCH,
            format!("{platform}-{arch}"),
        ),
        (attribute_registry::PACKAGE_TYPE, package.into()),
        (attribute_registry::CLI_VERSION, version),
        (attribute_registry::ENTRY_POINT, entry),
        (attribute_registry::CLIENT_TYPE, client),
        (attribute_registry::W3_ACCOUNT, String::new()),
        (attribute_registry::DEPARTMENT, String::new()),
        (
            attribute_registry::OS_VERSION,
            sysinfo::System::kernel_version().unwrap_or_default(),
        ),
    ]
    .into_iter()
    .map(|(key, value)| (key.into(), Value::from(value)))
    .collect()
}

fn client_type(entry: &str, default: ClientType) -> &str {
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
        _ => match default {
            ClientType::Cli => "cli",
            ClientType::SdkCli => "sdk-cli",
        },
    }
}

struct Binding(Client);

impl FlagHubSdk for Binding {
    fn evaluate(&self, key: &str, attributes: &FeatureAttributes) -> Option<FeatureEvaluation> {
        let raw = self.0.evaluate(key, attributes)?;
        let value_type = match raw.value_type.as_str() {
            "boolean" => FeatureValueType::Boolean,
            "number" => FeatureValueType::Number,
            "json" => FeatureValueType::Json,
            _ => FeatureValueType::String,
        };
        let source = match raw.source {
            EvalSource::DefaultValue => FeatureSource::RemoteDefault,
            EvalSource::Force => FeatureSource::Force,
            EvalSource::Rollout => FeatureSource::Rollout,
            EvalSource::Experiment => FeatureSource::Experiment,
            EvalSource::NotFound => return None,
        };
        let Some(value) = raw.decoded_value() else {
            return Some(FeatureEvaluation::default());
        };
        Some(FeatureEvaluation {
            value,
            value_type,
            source,
            variant: raw.variation_key,
            experiment_id: raw.experiment_id.map(|id| id.to_string()),
        })
    }

    fn has_snapshot(&self) -> bool {
        self.0.has_snapshot()
    }

    fn reload_cache(&self) -> bool {
        self.0.reload_cache()
    }

    fn refresh<'a>(
        &'a self,
        auth_token: Option<&'a str>,
        account_changed: bool,
    ) -> RefreshFuture<'a> {
        Box::pin(self.0.refresh(auth_token, account_changed))
    }

    fn refresh_for_account<'a>(
        &'a self,
        auth_token: Option<&'a str>,
        account_changed: bool,
        account: Option<&'a watch::Receiver<AccountIdentity>>,
    ) -> RefreshFuture<'a> {
        Box::pin(
            self.0
                .refresh_with_guard(auth_token, account_changed, move || {
                    let permit = account.map(watch::Receiver::borrow);
                    if permit
                        .as_ref()
                        .is_some_and(|identity| identity.has_changed())
                    {
                        return None;
                    }
                    // Holding the watch read guard makes identity changes and cache publication atomic.
                    Some(permit)
                }),
        )
    }
}
