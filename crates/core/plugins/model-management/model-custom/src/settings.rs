use crate::{ProviderRegistration, discovery::RemoteModelsFetcher, retry::RetryAdapter};
use agent_model_inference_support::gateway_address::{
    MODEL_GATEWAY_LOG_TARGET, allow_insecure_model_http, parse_gateway_uri,
};
use configuration_and_feature_flags_contracts::settings::Document;
use core_contracts::{
    Modality, ModelAdapter, ModelCapabilities, ModelProviderInfo, ModelRef, ModelRole,
};
use model_providers_contracts::model_defaults::{
    ModelDefaults, RequestExtensions, SettingsModelGateway, ThinkingFormat,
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
    pub(super) selected: Option<ModelRef>,
    pub(super) active_provider: Option<String>,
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
    #[serde(skip)]
    from_project: bool,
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
    // Legacy hint only. A malformed hint must not invalidate a provider document.
    #[serde(default, rename = "activeProvider")]
    active_provider: serde_json::Value,
    #[serde(default)]
    providers: BTreeMap<String, CustomProviderSettings>,
    #[serde(default, rename = "modelCapabilities")]
    capabilities: BTreeMap<String, ModelSettingsCapabilities>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomProviderSettings {
    #[serde(skip)]
    from_project: bool,
    pub api_base_url: Option<String>,
    name: Option<String>,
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
    #[serde(default)]
    configured_models: BTreeSet<String>,
    #[serde(default)]
    excluded_models: BTreeSet<String>,
    temperature: Option<f64>,
    top_p: Option<f64>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    extra_body: Option<serde_json::Value>,
    extra_metadata: Option<serde_json::Value>,
    #[serde(default)]
    metadata_passthrough: bool,
    #[serde(default)]
    pub disabled: bool,
    retry: Option<crate::provider_store::ProviderRetry>,
    #[serde(default, rename = "modelCapabilities")]
    capabilities: BTreeMap<String, ModelSettingsCapabilities>,
    #[serde(default)]
    model_defaults: BTreeMap<String, ModelDefaults>,
    thinking_format: Option<ThinkingFormat>,
    reasoning_effort_none: Option<bool>,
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
    pub(super) excluded_models: BTreeSet<String>,
    capabilities: BTreeMap<String, ModelSettingsCapabilities>,
    defaults: BTreeMap<String, ModelDefaults>,
    thinking_format: Option<ThinkingFormat>,
    reasoning_effort_none: Option<bool>,
    max_retries: Option<u32>,
    credential_revision: [u8; 32],
    pub(super) profile: String,
    temperature: Option<u64>,
    top_p: Option<u64>,
    pub(super) header_revision: Option<[u8; 32]>,
    extensions: Arc<RequestExtensions>,
}

impl SettingsModelPolicy {
    pub(super) fn defaults_for(&self, model: &str) -> ModelDefaults {
        let mut defaults = self.defaults.get(model).cloned().unwrap_or_default();
        defaults.thinking_format = defaults.thinking_format.or(self.thinking_format);
        defaults.reasoning_effort_none = defaults
            .reasoning_effort_none
            .or(self.reasoning_effort_none);
        defaults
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
        discovered_format: Option<ThinkingFormat>,
    ) -> io::Result<Arc<dyn ModelAdapter>> {
        let configured = self.capabilities.get(model).cloned().unwrap_or_default();
        let output_limit = configured
            .apply(ModelCapabilities::default())
            .max_output_tokens;
        let mut defaults = self.defaults_for(model);
        defaults.thinking_format = defaults.thinking_format.or(discovered_format);
        let adapter = gateway.model_with_extensions(
            model,
            defaults,
            output_limit,
            self.extensions.clone(),
        )?;
        Ok(RetryAdapter::configured(
            adapter,
            self.max_retries,
            configured,
            roles,
            Some(self.credential_revision),
        ))
    }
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
    /// 优先使用显式协议，兼容旧的 provider 字段。两者缺省时选用 Chat。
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

    fn max_retries(&self) -> Option<u32> {
        self.retry.as_ref().map(|retry| {
            if retry.enabled == Some(false) {
                0
            } else {
                retry.max_retries.unwrap_or(2)
            }
        })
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

    /// 优先解密已配置的凭据，再尝试明文和宿主允许的环境变量。解密失败直接交付错误。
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
    /// 解析用户和项目 Settings。同名项目接入整条覆盖用户接入，其他接入仍可使用。
    pub fn parse(user: Option<&[u8]>, project: Option<&[u8]>) -> io::Result<Self> {
        Self::merge(parse_document(user)?, parse_document(project)?)
    }

    /// Consume the trusted Settings projections without reparsing file contents.
    pub fn from_documents(user: Option<&Document>, project: Option<&Document>) -> io::Result<Self> {
        let decode = |input: Option<&Document>| {
            input
                .map(|document| {
                    serde_json::to_value(document)
                        .and_then(serde_json::from_value)
                        .map_err(invalid_settings)
                })
                .transpose()
                .map(Option::unwrap_or_default)
        };
        Self::merge(decode(user)?, decode(project)?)
    }

    fn merge(user: SettingsDocument, mut project: SettingsDocument) -> io::Result<Self> {
        for provider in project.enterprise.providers.values_mut() {
            provider.from_project = true;
        }
        for provider in project.providers.values_mut() {
            provider.from_project = true;
        }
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
        let nonblank = |value: &String| !value.trim().is_empty();
        let provider_id = project
            .provider
            .filter(nonblank)
            .or(user.provider.filter(nonblank));
        let selected = project
            .model
            .filter(nonblank)
            .or(user.model.filter(nonblank))
            .map(|model_id| ModelRef {
                provider_id,
                model_id,
            });
        let active_provider = [
            project.enterprise.active_provider,
            user.enterprise.active_provider,
        ]
        .iter()
        .filter_map(|v| v.as_str())
        .find(|v| !v.trim().is_empty())
        .map(str::to_owned);
        Ok(Self {
            providers,
            legacy_providers,
            selected,
            active_provider,
            capabilities,
        })
    }

    /// 把启用的 Settings 接入准备成可注册的模型路由。先用宿主的编解码器清单筛选
    /// 协议，再解析凭据并构造同一接入的网关。旧格式接入仍可按 Chat 协议装配。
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
        let mut registrations = Vec::new();
        let allow_http = allow_insecure_model_http();
        for (id, provider) in &self.providers {
            let protocol = provider.protocol();
            if provider.disabled {
                continue;
            }
            if !profile_available(protocol.profile()) {
                warn_unavailable(id, "PROTOCOL_PROFILE_UNREGISTERED");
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
            if parse_gateway_uri(url, allow_http && !provider.from_project).is_none() {
                warn_unavailable(id, "provider_invalid_address");
                continue;
            }
            let Some(key) = provider.bearer(&decrypt, allow_environment)? else {
                continue;
            };
            let Some(gateway) =
                opened_gateway(id, connect(protocol, url, &key, provider.request_options()))?
            else {
                continue;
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
                excluded_models: provider.excluded_models.clone(),
                capabilities,
                defaults: provider.model_defaults.clone(),
                thinking_format: provider.thinking_format,
                reasoning_effort_none: provider.reasoning_effort_none,
                max_retries: provider.max_retries(),
                credential_revision: Sha256::digest(key.as_bytes()).into(),
                profile: protocol.profile().to_owned(),
                temperature: provider.temperature.map(f64::to_bits),
                top_p: provider.top_p.map(f64::to_bits),
                header_revision: provider.header_revision(),
                extensions: Arc::new(RequestExtensions {
                    body: provider
                        .extra_body
                        .as_ref()
                        .and_then(|v| v.as_object())
                        .cloned()
                        .unwrap_or_default(),
                    metadata: provider
                        .extra_metadata
                        .as_ref()
                        .and_then(|v| v.as_object())
                        .cloned()
                        .unwrap_or_default(),
                    metadata_passthrough: provider.metadata_passthrough,
                    // A project can choose its own gateway. Never send it process-wide extras.
                    allow_environment: allow_environment && !provider.from_project,
                }),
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
            .chain(provider.configured_models.iter().map(String::as_str))
            .filter(|value| !value.trim().is_empty() && seen.insert(*value))
            .collect();
            for model in policy
                .defaults
                .keys()
                .filter(|model| !seen.contains(model.as_str()))
            {
                policy.model_adapter(gateway.as_ref(), model, Vec::new(), None)?;
            }
            let adapters = models
                .iter()
                .map(|model| {
                    Ok((
                        (*model).to_owned(),
                        policy.model_adapter(
                            gateway.as_ref(),
                            model,
                            provider.roles_for(model),
                            None,
                        )?,
                    ))
                })
                .collect::<io::Result<_>>()?;
            let mut registration = ProviderRegistration {
                info: ModelProviderInfo {
                    id: id.clone(),
                    name: provider
                        .name
                        .as_deref()
                        .filter(|name| !name.trim().is_empty())
                        .unwrap_or(id)
                        .to_owned(),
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
        if profile_available("openai-chat") {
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
                if parse_gateway_uri(url, allow_http && !provider.from_project).is_none() {
                    warn_unavailable(id, "provider_invalid_address");
                    continue;
                }
                let Ok(key) = decrypt(ciphertext) else {
                    // A machine-bound legacy credential may belong to another installation.
                    continue;
                };
                let Some(gateway) = opened_gateway(
                    id,
                    connect(
                        ModelProtocol::OpenAiChat,
                        url,
                        &key,
                        GatewayRequestOptions::default(),
                    ),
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
            .and_then(|selected| {
                resolve_choice(
                    selected,
                    self.active_provider.as_deref(),
                    registrations
                        .iter()
                        .filter(|registration| {
                            registration.listed || selected.provider_id.is_some()
                        })
                        .filter(|registration| {
                            registration.adapters.contains_key(&selected.model_id)
                        })
                        .map(|registration| registration.info.id.as_str()),
                )
            })
            .unwrap_or_else(|| ModelRef {
                provider_id: Some(first.info.id.clone()),
                model_id: first.info.default_model.clone(),
            });
        Ok(Some((default, registrations)))
    }
}

// Do not infer a protocol or split the model ID at a slash. A legacy hint
// breaks a tie only among providers that can actually serve this exact ID.
fn resolve_choice<'a>(
    selected: &ModelRef,
    hint: Option<&str>,
    mut candidates: impl Iterator<Item = &'a str>,
) -> Option<ModelRef> {
    let provider = if let Some(explicit) = selected.provider_id.as_deref() {
        candidates.find(|id| *id == explicit)?
    } else {
        let first = candidates.next()?;
        match candidates.next() {
            None => first,
            Some(second) => [first, second]
                .into_iter()
                .chain(candidates)
                .find(|id| Some(*id) == hint)?,
        }
    };
    Some(ModelRef {
        provider_id: Some(provider.to_owned()),
        model_id: selected.model_id.clone(),
    })
}

pub(super) fn resolve_published_choice(
    catalog: &model_access_contracts::services::LlmRuntime,
    scope: Option<&core_contracts::ModelRouteScope>,
    selected: ModelRef,
    hint: Option<&str>,
) -> Option<ModelRef> {
    let available = |model: &ModelRef| {
        scope
            .map_or_else(
                || catalog.resolve(model),
                |scope| catalog.resolve_for(scope, model),
            )
            .is_some()
    };
    if selected.provider_id.is_some() {
        return available(&selected).then_some(selected);
    }
    let providers = scope.map_or_else(|| catalog.providers(), |scope| catalog.providers_for(scope));
    let result = resolve_choice(
        &selected,
        hint,
        providers
            .iter()
            .filter(|provider| provider.models.contains(&selected.model_id))
            .filter(|provider| {
                available(&ModelRef {
                    provider_id: Some(provider.id.clone()),
                    model_id: selected.model_id.clone(),
                })
            })
            .map(|provider| provider.id.as_str()),
    );
    if result.is_none() {
        agent_telemetry::event!(
            Debug,
            "Configured model has no unambiguous available provider"
        );
        tracing::debug!("Configured model has no unambiguous available provider");
    }
    result
}

// Isolate provider-local failures only at the gateway boundary. Credential
// decryption, model defaults and unrelated I/O still propagate to the caller.
fn opened_gateway(
    id: &str,
    result: io::Result<Arc<dyn SettingsModelGateway>>,
) -> io::Result<Option<Arc<dyn SettingsModelGateway>>> {
    use io::ErrorKind;
    let error = match result {
        Ok(gateway) => return Ok(Some(gateway)),
        Err(error) => error,
    };
    let reason = match error.kind() {
        ErrorKind::Unsupported => "PROTOCOL_PROFILE_UNREGISTERED",
        ErrorKind::InvalidInput => "provider_invalid_gateway",
        ErrorKind::ConnectionRefused
        | ErrorKind::ConnectionReset
        | ErrorKind::TimedOut
        | ErrorKind::NotConnected
        | ErrorKind::HostUnreachable
        | ErrorKind::NetworkUnreachable => "provider_unavailable",
        _ => return Err(error),
    };
    warn_unavailable(id, reason);
    Ok(None)
}

fn warn_unavailable(provider_id: &str, reason: &'static str) {
    agent_telemetry::event!(Warn, "Skipping an unavailable custom model provider");
    tracing::warn!(
        target: MODEL_GATEWAY_LOG_TARGET,
        provider_id = agent_model_inference_support::observation::diagnostic_id(provider_id),
        "error.type" = reason,
        "Skipping an unavailable custom model provider"
    );
}

fn parse_document(input: Option<&[u8]>) -> io::Result<SettingsDocument> {
    let Some(input) = input else {
        return Ok(SettingsDocument::default());
    };
    serde_json::from_slice(input).map_err(invalid_settings)
}

fn invalid_settings(_: serde_json::Error) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid custom provider settings",
    )
}

fn deserialize_secret<'de, D>(deserializer: D) -> Result<Option<Zeroizing<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(|key| key.map(Zeroizing::new))
}
