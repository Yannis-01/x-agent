use crate::{ProviderRegistration, discovery::RemoteModelsFetcher, retry::RetryAdapter};
use core_contracts::{
    CustomModelCache, CustomModelGateway, ModelProviderInfo, ModelRef, ModelRole,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    sync::Arc,
};
use zeroize::Zeroizing;

#[cfg(test)]
#[path = "../tests/unit/settings.rs"]
mod tests;

/// Settings-owned custom provider declarations, before runtime registration.
pub struct CustomSettings {
    pub providers: BTreeMap<String, CustomProviderSettings>,
    pub legacy_providers: BTreeMap<String, LegacyProviderSettings>,
    selected: Option<ModelRef>,
    capabilities: BTreeMap<String, ModelSettingsCapabilities>,
}

#[derive(Deserialize, Default)]
struct SettingsDocument {
    #[serde(default)]
    enterprise: EnterpriseSettings,
    #[serde(default)]
    providers: BTreeMap<String, LegacyProviderSettings>,
    provider: Option<String>,
    model: Option<String>,
}

#[derive(Deserialize)]
pub struct LegacyProviderSettings {
    #[serde(default)]
    pub models: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    pub disabled: bool,
    #[serde(default)]
    options: LegacyProviderOptions,
}

#[derive(Deserialize, Default)]
struct LegacyProviderOptions {
    #[serde(rename = "baseURL")]
    base_url: Option<String>,
    #[serde(rename = "apiKey", default, deserialize_with = "deserialize_secret")]
    api_key: Option<Zeroizing<String>>,
}

impl LegacyProviderSettings {
    pub fn base_url(&self) -> Option<&str> {
        self.options.base_url.as_deref()
    }

    pub fn encrypted_api_key(&self) -> Option<&str> {
        self.options.api_key.as_ref().map(|key| key.as_str())
    }
}

#[derive(Deserialize, Default)]
struct EnterpriseSettings {
    #[serde(default)]
    providers: BTreeMap<String, CustomProviderSettings>,
    #[serde(default, rename = "modelCapabilities")]
    capabilities: BTreeMap<String, ModelSettingsCapabilities>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomProviderSettings {
    pub api_base_url: Option<String>,
    protocol: Option<String>,
    #[serde(default, deserialize_with = "deserialize_secret")]
    api_key: Option<Zeroizing<String>>,
    #[serde(default, deserialize_with = "deserialize_secret")]
    encrypted_api_key: Option<Zeroizing<String>>,
    api_key_env: Option<String>,
    pub main_model: Option<String>,
    pub small_model: Option<String>,
    pub deep_model: Option<String>,
    pub vl_model: Option<String>,
    #[serde(default)]
    pub disabled: bool,
    retry: Option<RetrySettings>,
    #[serde(default, rename = "modelCapabilities")]
    capabilities: BTreeMap<String, ModelSettingsCapabilities>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct ModelSettingsCapabilities {
    max_output_tokens: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RetrySettings {
    enabled: Option<bool>,
    max_retries: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelProtocol<'a> {
    OpenAiChat,
    OpenAiResponses,
    Unregistered(&'a str),
}

impl CustomProviderSettings {
    pub fn protocol(&self) -> ModelProtocol<'_> {
        match self.protocol.as_deref() {
            None | Some("openai" | "openai-chat") => ModelProtocol::OpenAiChat,
            Some("openai-responses") => ModelProtocol::OpenAiResponses,
            Some(protocol) => ModelProtocol::Unregistered(protocol),
        }
    }

    pub fn encrypted_api_key(&self) -> Option<&str> {
        self.encrypted_api_key.as_ref().map(|key| key.as_str())
    }

    pub fn plaintext_api_key(&self) -> Option<&str> {
        if self.encrypted_api_key.is_some() {
            return None;
        }
        self.api_key.as_ref().map(|key| key.as_str())
    }

    fn max_retries(&self) -> u32 {
        self.retry
            .as_ref()
            .filter(|retry| retry.enabled != Some(false))
            .map_or(0, |retry| retry.max_retries.unwrap_or(2))
    }

    fn roles_for(&self, model: &str) -> Vec<ModelRole> {
        [
            (self.main_model.as_deref(), ModelRole::Main),
            (self.small_model.as_deref(), ModelRole::Small),
            (self.deep_model.as_deref(), ModelRole::Deep),
            (self.vl_model.as_deref(), ModelRole::Vl),
        ]
        .into_iter()
        .filter_map(|(id, role)| (id == Some(model)).then_some(role))
        .collect()
    }

    fn bearer(
        &self,
        decrypt: &impl Fn(&str) -> io::Result<Zeroizing<String>>,
        allow_environment: bool,
    ) -> io::Result<Option<Zeroizing<String>>> {
        if let Some(encrypted) = self.encrypted_api_key() {
            return decrypt(encrypted).map(Some);
        }
        if let Some(key) = self
            .plaintext_api_key()
            .filter(|key| !key.trim().is_empty())
        {
            return Ok(Some(Zeroizing::new(key.to_owned())));
        }
        if !allow_environment {
            return Ok(None);
        }
        let Some(variable) = self.api_key_env.as_deref() else {
            return Ok(None);
        };
        if variable.is_empty()
            || !variable
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid model credential environment variable",
            ));
        }
        match std::env::var(variable) {
            Ok(key) if !key.trim().is_empty() => Ok(Some(Zeroizing::new(key))),
            Ok(_) | Err(std::env::VarError::NotPresent) => Ok(None),
            Err(_) => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "model credential is not text",
            )),
        }
    }
}

impl CustomSettings {
    /// Each project declaration replaces the whole same-name user declaration.
    pub fn parse(user: Option<&[u8]>, project: Option<&[u8]>) -> io::Result<Self> {
        let user = parse_document(user)?;
        let project = parse_document(project)?;
        let mut providers = user.enterprise.providers;
        providers.extend(project.enterprise.providers);
        let mut capabilities = user.enterprise.capabilities;
        capabilities.extend(project.enterprise.capabilities);
        let mut legacy_providers = user.providers;
        legacy_providers.extend(project.providers);
        let selected = project
            .provider
            .zip(project.model)
            .or_else(|| user.provider.zip(user.model))
            .map(|(provider_id, model_id)| ModelRef {
                provider_id,
                model_id,
            });
        Ok(Self {
            providers,
            legacy_providers,
            selected,
            capabilities,
        })
    }

    /// Prepare HTTPS Chat registrations from complete, enabled Settings entries.
    pub fn prepare_chat(
        &self,
        connect: impl Fn(&str, &str) -> io::Result<Arc<dyn CustomModelGateway>>,
    ) -> io::Result<Option<(ModelRef, Vec<ProviderRegistration>)>> {
        self.prepare_providers(
            |protocol, url, key| match protocol {
                ModelProtocol::OpenAiChat => connect(url, key).map(Some),
                _ => Ok(None),
            },
            |_| {
                Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "no model credential decryptor",
                ))
            },
            false,
            false,
            None,
        )
    }

    /// Assemble configured protocols using the host's transport and credential resolver.
    pub fn prepare_models(
        &self,
        connect: impl Fn(ModelProtocol<'_>, &str, &str) -> io::Result<Arc<dyn CustomModelGateway>>,
        decrypt: impl Fn(&str) -> io::Result<Zeroizing<String>>,
        allow_environment: bool,
        cache: Option<Arc<dyn CustomModelCache>>,
    ) -> io::Result<Option<(ModelRef, Vec<ProviderRegistration>)>> {
        self.prepare_providers(
            |protocol, url, key| connect(protocol, url, key).map(Some),
            decrypt,
            allow_environment,
            true,
            cache,
        )
    }

    fn prepare_providers(
        &self,
        connect: impl Fn(
            ModelProtocol<'_>,
            &str,
            &str,
        ) -> io::Result<Option<Arc<dyn CustomModelGateway>>>,
        decrypt: impl Fn(&str) -> io::Result<Zeroizing<String>>,
        allow_environment: bool,
        include_legacy: bool,
        cache: Option<Arc<dyn CustomModelCache>>,
    ) -> io::Result<Option<(ModelRef, Vec<ProviderRegistration>)>> {
        let mut registrations = Vec::new();
        for (id, provider) in &self.providers {
            let protocol = provider.protocol();
            if provider.disabled || matches!(protocol, ModelProtocol::Unregistered(_)) {
                continue;
            }
            if !include_legacy
                && (protocol != ModelProtocol::OpenAiChat || provider.encrypted_api_key().is_some())
            {
                continue;
            }
            let (Some(url), Some(main)) = (
                provider
                    .api_base_url
                    .as_deref()
                    .filter(|value| !value.trim().is_empty()),
                provider
                    .main_model
                    .as_deref()
                    .filter(|value| !value.trim().is_empty()),
            ) else {
                continue;
            };
            let Some(key) = provider.bearer(&decrypt, allow_environment)? else {
                continue;
            };
            let Some(gateway) = connect(protocol, url, &key)? else {
                continue;
            };
            let credential_revision = Sha256::digest(key.as_bytes()).into();
            let mut seen = BTreeSet::new();
            let models: Vec<_> = [
                Some(main),
                provider.small_model.as_deref(),
                provider.deep_model.as_deref(),
                provider.vl_model.as_deref(),
            ]
            .into_iter()
            .flatten()
            .filter(|value| !value.trim().is_empty() && seen.insert(*value))
            .collect();
            let adapters = models
                .iter()
                .map(|model| {
                    let adapter = gateway.model_adapter(model)?;
                    let max_output_tokens = provider
                        .capabilities
                        .get(*model)
                        .and_then(|capabilities| capabilities.max_output_tokens)
                        .or_else(|| {
                            self.capabilities
                                .get(*model)
                                .and_then(|capabilities| capabilities.max_output_tokens)
                        })
                        .filter(|limit| *limit > 0);
                    Ok((
                        (*model).to_owned(),
                        RetryAdapter::configured(
                            adapter,
                            provider.max_retries(),
                            max_output_tokens,
                            provider.roles_for(model),
                            Some(credential_revision),
                        ),
                    ))
                })
                .collect::<io::Result<_>>()?;
            let mut registration = ProviderRegistration {
                info: ModelProviderInfo {
                    id: id.clone(),
                    name: id.clone(),
                    models: models.into_iter().map(str::to_owned).collect(),
                    default_model: main.to_owned(),
                },
                adapters,
                listed: true,
                discovery: None,
            };
            if let Some(cache) = &cache {
                registration.discovery = Some(Arc::new(RemoteModelsFetcher::for_settings(
                    &registration,
                    gateway,
                    cache.clone(),
                    url,
                    &key,
                    provider.max_retries(),
                )));
            }
            registrations.push(registration);
        }
        if include_legacy {
            for (id, provider) in &self.legacy_providers {
                if provider.disabled || self.providers.contains_key(id) {
                    continue;
                }
                let (Some(url), Some(ciphertext), Some(main)) = (
                    provider.base_url(),
                    provider.encrypted_api_key(),
                    provider.models.keys().next(),
                ) else {
                    continue;
                };
                let Ok(key) = decrypt(ciphertext) else {
                    // A machine-bound legacy credential may belong to another installation.
                    continue;
                };
                let Some(gateway) = connect(ModelProtocol::OpenAiChat, url, &key)? else {
                    continue;
                };
                let adapters = provider
                    .models
                    .keys()
                    .map(|model| Ok((model.clone(), gateway.model_adapter(model)?)))
                    .collect::<io::Result<_>>()?;
                registrations.push(ProviderRegistration {
                    info: ModelProviderInfo {
                        id: id.clone(),
                        name: id.clone(),
                        models: vec![main.clone()],
                        default_model: main.clone(),
                    },
                    adapters,
                    listed: false,
                    discovery: None,
                });
            }
        }
        let Some(first) = registrations
            .iter()
            .find(|registration| registration.listed)
            .or_else(|| registrations.first())
        else {
            return Ok(None);
        };
        let default = self
            .selected
            .as_ref()
            .filter(|selected| {
                registrations.iter().any(|registration| {
                    registration.info.id == selected.provider_id
                        && registration.adapters.contains_key(&selected.model_id)
                })
            })
            .cloned()
            .unwrap_or_else(|| ModelRef {
                provider_id: first.info.id.clone(),
                model_id: first.info.default_model.clone(),
            });
        Ok(Some((default, registrations)))
    }
}

fn parse_document(input: Option<&[u8]>) -> io::Result<SettingsDocument> {
    let Some(input) = input else {
        return Ok(SettingsDocument::default());
    };
    serde_json::from_slice(input).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid custom provider settings",
        )
    })
}

fn deserialize_secret<'de, D>(deserializer: D) -> Result<Option<Zeroizing<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(|key| key.map(Zeroizing::new))
}
