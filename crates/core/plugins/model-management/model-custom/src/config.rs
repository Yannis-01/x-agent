use core_contracts::ModelRef;
use core_contracts::{ModelAdapter, ModelProviderInfo};
use serde::Deserialize;
use std::{collections::BTreeMap, fs, io, iter, path::Path, sync::Arc};
use zeroize::Zeroizing;

const PROVIDER_ID: &str = "volcano";
const CREDENTIAL_ENV: &str = "VOLCANO_API_KEY";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomModelConfig {
    default: ModelRef,
    providers: [ProviderConfig; 1],
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum ProviderConfig {
    Volcano {
        base_url: String,
        #[serde(default)]
        models: Vec<String>,
    },
}

impl CustomModelConfig {
    pub fn load(path: &Path) -> io::Result<Self> {
        let config: Self = serde_json::from_slice(&fs::read(path)?).map_err(|_| {
            invalid("model-config must specify one volcano provider and a default model")
        })?;
        config.validate()?;
        Ok(config)
    }

    pub fn default_model(&self) -> &ModelRef {
        &self.default
    }

    /// 这份配置只服务一个接入；配置省略接入标识时按该接入取键。
    pub fn provider_id(&self) -> &str {
        self.default.provider_id.as_deref().unwrap_or(PROVIDER_ID)
    }

    pub(super) fn declared_models(&self) -> impl Iterator<Item = &str> {
        let [ProviderConfig::Volcano { models, .. }] = &self.providers;
        iter::once(self.default.model_id.as_str()).chain(models.iter().map(String::as_str))
    }

    pub fn connection(&self) -> io::Result<ModelConnection<'_>> {
        self.validate()?;
        let bearer = crate::env_access::ENVIRONMENT
            .var(CREDENTIAL_ENV)
            .map(Zeroizing::new)
            .map_err(|_| invalid(format!("missing environment variable {CREDENTIAL_ENV}")))?;
        Ok(ModelConnection {
            base_url: self.base_url(),
            bearer,
        })
    }

    pub fn prepare(
        &self,
        adapters: BTreeMap<String, Arc<dyn ModelAdapter>>,
    ) -> io::Result<ProviderRegistration> {
        self.validate()?;
        if !adapters.contains_key(&self.default.model_id) {
            return Err(invalid(
                "default model adapter is missing from the volcano catalog",
            ));
        }
        if !adapters.keys().all(|model| valid_id(model)) {
            return Err(invalid("volcano catalog contains an invalid model ID"));
        }
        Ok(ProviderRegistration {
            info: ModelProviderInfo {
                id: PROVIDER_ID.into(),
                name: "Volcano".into(),
                models: adapters.keys().cloned().collect(),
                default_model: self.default.model_id.clone(),
            },
            adapters,
            listed: true,
            discovery: None,
        })
    }

    fn base_url(&self) -> &str {
        let [ProviderConfig::Volcano { base_url, .. }] = &self.providers;
        base_url
    }

    fn validate(&self) -> io::Result<()> {
        if self.default.provider_id.as_deref() != Some(PROVIDER_ID)
            || !valid_id(&self.default.model_id)
        {
            return Err(invalid("default must identify a volcano model"));
        }
        let [ProviderConfig::Volcano { models, .. }] = &self.providers;
        if !models.iter().all(|model| valid_id(model)) {
            return Err(invalid("volcano models contains an invalid model ID"));
        }
        let base_url = self.base_url();
        if base_url.trim().is_empty() || base_url.chars().any(char::is_control) {
            return Err(invalid("volcano base_url is invalid"));
        }
        Ok(())
    }
}

/// Gateway settings passed to the host's selected protocol implementation.
pub struct ModelConnection<'a> {
    pub base_url: &'a str,
    bearer: Zeroizing<String>,
}

impl ModelConnection<'_> {
    pub fn bearer(&self) -> &str {
        &self.bearer
    }
}

#[derive(Clone)]
pub struct ProviderRegistration {
    pub(super) info: ModelProviderInfo,
    pub(super) adapters: BTreeMap<String, Arc<dyn ModelAdapter>>,
    pub(super) listed: bool,
    pub(super) discovery: Option<Arc<crate::discovery::RemoteModelsFetcher>>,
}

impl ProviderRegistration {
    pub fn provider_id(&self) -> &str {
        &self.info.id
    }

    pub fn is_listed(&self) -> bool {
        self.listed
    }

    pub fn into_parts(self) -> (ModelProviderInfo, BTreeMap<String, Arc<dyn ModelAdapter>>) {
        (self.info, self.adapters)
    }
}

fn valid_id(value: &str) -> bool {
    !value.trim().is_empty() && !value.chars().any(char::is_control)
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}
