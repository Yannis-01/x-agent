use crate::{ProviderRegistration, discovery::RemoteModelsFetcher, retry::RetryAdapter};
use core_contracts::{
    Modality, ModelAdapter, ModelCapabilities, ModelProviderInfo, ModelRef, ModelRole,
};
use model_providers_contracts::model_defaults::{ModelDefaults, SettingsModelGateway};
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
    provider: Option<String>,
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
    temperature: Option<f64>,
    top_p: Option<f64>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    pub disabled: bool,
    retry: Option<RetrySettings>,
    #[serde(default, rename = "modelCapabilities")]
    capabilities: BTreeMap<String, ModelSettingsCapabilities>,
    #[serde(default)]
    model_defaults: BTreeMap<String, ModelDefaults>,
}

#[derive(Clone, Deserialize, Default, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(super) struct ModelSettingsCapabilities {
    context_window: Option<u64>,
    max_input_tokens: Option<u64>,
    max_output_tokens: Option<u64>,
    max_thinking_tokens: Option<u64>,
    input_modalities: Option<Vec<String>>,
    output_modalities: Option<Vec<String>>,
}

impl ModelSettingsCapabilities {
    fn overlay(&mut self, configured: &Self) {
        self.context_window = configured.context_window.or(self.context_window);
        self.max_input_tokens = configured.max_input_tokens.or(self.max_input_tokens);
        self.max_output_tokens = configured.max_output_tokens.or(self.max_output_tokens);
        self.max_thinking_tokens = configured.max_thinking_tokens.or(self.max_thinking_tokens);
        if let Some(input) = &configured.input_modalities {
            self.input_modalities = Some(input.clone());
        }
        if let Some(output) = &configured.output_modalities {
            self.output_modalities = Some(output.clone());
        }
    }

    pub(super) fn max_output_tokens(&self) -> Option<u64> {
        self.max_output_tokens.filter(|limit| *limit != 0)
    }

    pub(super) fn apply(&self, mut capabilities: ModelCapabilities) -> ModelCapabilities {
        let as_limit = |limit: Option<u64>| {
            limit
                .and_then(|limit| u32::try_from(limit).ok())
                .filter(|limit| *limit != 0)
        };
        capabilities.context_window = as_limit(self.context_window).or(capabilities.context_window);
        capabilities.max_input_tokens =
            as_limit(self.max_input_tokens).or(capabilities.max_input_tokens);
        capabilities.max_output_tokens =
            as_limit(self.max_output_tokens()).or(capabilities.max_output_tokens);
        capabilities.max_thinking_tokens =
            as_limit(self.max_thinking_tokens).or(capabilities.max_thinking_tokens);
        capabilities.input_modalities = modalities(
            self.input_modalities.as_deref(),
            capabilities.input_modalities,
        );
        capabilities.output_modalities = modalities(
            self.output_modalities.as_deref(),
            capabilities.output_modalities,
        );
        capabilities
    }
}

fn modalities(
    configured: Option<&[String]>,
    supported: Option<Vec<Modality>>,
) -> Option<Vec<Modality>> {
    let Some(configured) = configured else {
        return supported;
    };
    Some(
        configured
            .iter()
            .map(|name| match name.as_str() {
                "text" => Modality::Text,
                "image" => Modality::Image,
                "audio" => Modality::Audio,
                "video" => Modality::Video,
                _ => Modality::Other(name.clone()),
            })
            .filter(|modality| {
                supported
                    .as_ref()
                    .is_none_or(|supported| supported.contains(modality))
            })
            .collect(),
    )
}

#[derive(Clone, PartialEq)]
pub(super) struct SettingsModelPolicy {
    capabilities: BTreeMap<String, ModelSettingsCapabilities>,
    defaults: BTreeMap<String, ModelDefaults>,
    max_retries: u32,
    credential_revision: [u8; 32],
    profile: String,
    temperature: Option<u64>,
    top_p: Option<u64>,
    pub(super) header_revision: Option<[u8; 32]>,
}

impl SettingsModelPolicy {
    pub(super) fn defaults_for(&self, model: &str) -> ModelDefaults {
        self.defaults.get(model).cloned().unwrap_or_default()
    }

    pub(super) fn catalog_defaults_for(&self, model: &str) -> ModelDefaults {
        let mut defaults = self.defaults_for(model);
        defaults.temperature = defaults
            .temperature
            .or(self.temperature.map(f64::from_bits));
        defaults.top_p = defaults.top_p.or(self.top_p.map(f64::from_bits));
        defaults
    }

    pub(super) fn model_adapter(
        &self,
        gateway: &dyn SettingsModelGateway,
        model: &str,
        roles: Vec<ModelRole>,
    ) -> io::Result<Arc<dyn ModelAdapter>> {
        let configured = self.capabilities.get(model).cloned().unwrap_or_default();
        let output_limit = configured
            .apply(ModelCapabilities::default())
            .max_output_tokens;
        let adapter = gateway.model_with_defaults(model, self.defaults_for(model), output_limit)?;
        Ok(RetryAdapter::configured(
            adapter,
            self.max_retries,
            configured,
            roles,
            Some(self.credential_revision),
        ))
    }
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
    /// A named profile requiring resolution by the host's codec registry.
    Named(&'a str),
}

/// Options from the same Settings entry as the selected upstream and credential.
#[derive(Clone, Copy, Default)]
pub struct GatewayRequestOptions<'a> {
    pub headers: Option<&'a BTreeMap<String, String>>,
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
}

impl<'a> ModelProtocol<'a> {
    pub fn profile(self) -> &'a str {
        match self {
            Self::OpenAiChat => "openai-chat",
            Self::OpenAiResponses => "openai-responses",
            Self::Named(profile) => profile,
        }
    }
}

impl CustomProviderSettings {
    pub fn protocol(&self) -> ModelProtocol<'_> {
        let legacy_protocol = self
            .provider
            .as_deref()
            .filter(|provider| matches!(*provider, "openai" | "openai-chat" | "openai-responses"));
        match self.protocol.as_deref().or(legacy_protocol) {
            None | Some("openai" | "openai-chat") => ModelProtocol::OpenAiChat,
            Some("openai-responses") => ModelProtocol::OpenAiResponses,
            Some(protocol) => ModelProtocol::Named(protocol),
        }
    }

    pub fn provider_kind(&self) -> Option<&str> {
        self.provider.as_deref()
    }

    pub fn request_options(&self) -> GatewayRequestOptions<'_> {
        GatewayRequestOptions {
            headers: Some(&self.headers),
            temperature: self.temperature,
            top_p: self.top_p,
        }
    }

    fn header_revision(&self) -> Option<[u8; 32]> {
        if self.headers.is_empty() {
            return None;
        }
        let mut digest = Sha256::new();
        for (name, value) in &self.headers {
            digest.update((name.len() as u64).to_le_bytes());
            digest.update(name);
            digest.update((value.len() as u64).to_le_bytes());
            digest.update(value);
        }
        Some(digest.finalize().into())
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
        for defaults in providers
            .values()
            .flat_map(|provider| provider.model_defaults.values())
        {
            defaults.validate(None)?;
        }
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
        connect: impl Fn(&str, &str) -> io::Result<Arc<dyn SettingsModelGateway>>,
    ) -> io::Result<Option<(ModelRef, Vec<ProviderRegistration>)>> {
        self.prepare_providers(
            |protocol, url, key, _| match protocol {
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
            false,
            |profile| profile == "openai-chat",
        )
    }

    /// Assemble configured protocols using the host's transport and credential resolver.
    pub fn prepare_models(
        &self,
        connect: impl Fn(ModelProtocol<'_>, &str, &str) -> io::Result<Arc<dyn SettingsModelGateway>>,
        decrypt: impl Fn(&str) -> io::Result<Zeroizing<String>>,
        allow_environment: bool,
        discover_models: bool,
    ) -> io::Result<Option<(ModelRef, Vec<ProviderRegistration>)>> {
        self.prepare_models_with_profiles(
            connect,
            decrypt,
            allow_environment,
            discover_models,
            |profile| matches!(profile, "openai-chat" | "openai-responses"),
        )
    }

    /// Use the host codec registry to admit named profiles before accessing credentials.
    pub fn prepare_models_with_profiles(
        &self,
        connect: impl Fn(ModelProtocol<'_>, &str, &str) -> io::Result<Arc<dyn SettingsModelGateway>>,
        decrypt: impl Fn(&str) -> io::Result<Zeroizing<String>>,
        allow_environment: bool,
        discover_models: bool,
        profile_available: impl Fn(&str) -> bool,
    ) -> io::Result<Option<(ModelRef, Vec<ProviderRegistration>)>> {
        self.prepare_models_with_request_options(
            |protocol, url, key, _| connect(protocol, url, key),
            decrypt,
            allow_environment,
            discover_models,
            profile_available,
        )
    }

    /// Supply transport options from the same provider Settings entry.
    pub fn prepare_models_with_request_options(
        &self,
        connect: impl Fn(
            ModelProtocol<'_>,
            &str,
            &str,
            GatewayRequestOptions<'_>,
        ) -> io::Result<Arc<dyn SettingsModelGateway>>,
        decrypt: impl Fn(&str) -> io::Result<Zeroizing<String>>,
        allow_environment: bool,
        discover_models: bool,
        profile_available: impl Fn(&str) -> bool,
    ) -> io::Result<Option<(ModelRef, Vec<ProviderRegistration>)>> {
        self.prepare_providers(
            |protocol, url, key, options| connect(protocol, url, key, options).map(Some),
            decrypt,
            allow_environment,
            true,
            discover_models,
            profile_available,
        )
    }

    fn prepare_providers(
        &self,
        connect: impl Fn(
            ModelProtocol<'_>,
            &str,
            &str,
            GatewayRequestOptions<'_>,
        ) -> io::Result<Option<Arc<dyn SettingsModelGateway>>>,
        decrypt: impl Fn(&str) -> io::Result<Zeroizing<String>>,
        allow_environment: bool,
        include_legacy: bool,
        discover_models: bool,
        profile_available: impl Fn(&str) -> bool,
    ) -> io::Result<Option<(ModelRef, Vec<ProviderRegistration>)>> {
        let mut registrations = Vec::new();
        for (id, provider) in &self.providers {
            let protocol = provider.protocol();
            if provider.disabled || !profile_available(protocol.profile()) {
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
            let gateway = match connect(protocol, url, &key, provider.request_options()) {
                Ok(Some(gateway)) => gateway,
                Ok(None) => continue,
                Err(error)
                    if error.kind() == io::ErrorKind::Unsupported
                        && matches!(protocol, ModelProtocol::Named(_)) =>
                {
                    continue;
                }
                Err(error) => return Err(error),
            };
            let mut capabilities = self.capabilities.clone();
            for (model, configured) in &provider.capabilities {
                capabilities
                    .entry(model.clone())
                    .or_default()
                    .overlay(configured);
            }
            for (model, defaults) in &provider.model_defaults {
                let output = capabilities
                    .get(model)
                    .and_then(|caps| caps.apply(ModelCapabilities::default()).max_output_tokens);
                defaults.validate(output)?;
            }
            let policy = SettingsModelPolicy {
                capabilities,
                defaults: provider.model_defaults.clone(),
                max_retries: provider.max_retries(),
                credential_revision: Sha256::digest(key.as_bytes()).into(),
                profile: protocol.profile().to_owned(),
                temperature: provider.temperature.map(f64::to_bits),
                top_p: provider.top_p.map(f64::to_bits),
                header_revision: provider.header_revision(),
            };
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
            for model in policy
                .defaults
                .keys()
                .filter(|model| !seen.contains(model.as_str()))
            {
                policy.model_adapter(gateway.as_ref(), model, Vec::new())?;
            }
            let adapters = models
                .iter()
                .map(|model| {
                    Ok((
                        (*model).to_owned(),
                        policy.model_adapter(gateway.as_ref(), model, provider.roles_for(model))?,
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
            if discover_models {
                registration.discovery = Some(Arc::new(RemoteModelsFetcher::for_settings(
                    &registration,
                    gateway,
                    url,
                    &key,
                    policy,
                )));
            }
            registrations.push(registration);
        }
        if include_legacy && profile_available("openai-chat") {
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
                let Some(gateway) = connect(
                    ModelProtocol::OpenAiChat,
                    url,
                    &key,
                    GatewayRequestOptions::default(),
                )?
                else {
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
