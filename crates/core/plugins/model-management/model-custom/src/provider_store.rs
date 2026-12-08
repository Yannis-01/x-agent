//! Validate changes to the custom-provider section of a physical Settings document.

use configuration_and_feature_flags_contracts::settings::{Document, SettingsValue};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};
use zeroize::Zeroizing;

#[cfg(test)]
#[path = "../tests/unit/provider_store.rs"]
mod tests;

const PROJECT_OVERRIDE: &str = "provider_project_override";
const LEGACY_READ_ONLY: &str = "provider_legacy_read_only";
const MASKED_CREDENTIAL: &str = "******";

pub struct ProviderCredential(Zeroizing<String>);

impl<'de> Deserialize<'de> for ProviderCredential {
    fn deserialize<D: serde::Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        String::deserialize(input).map(|value| Self(Zeroizing::new(value)))
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProviderRetry {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_retries: Option<u32>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderPatch {
    #[serde(rename = "apiBaseUrl")]
    pub api_base_url: Option<String>,
    pub protocol: Option<String>,
    pub credential_ref: Option<ProviderCredential>,
    pub disabled: Option<bool>,
    pub retry: Option<ProviderRetry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelRowPatch {
    pub context_window: Option<u32>,
    pub max_output_tokens: Option<u32>,
}

pub enum ProviderMutation {
    Add(ProviderPatch),
    Edit(ProviderPatch),
    Remove,
    SetModel(String),
    ClearModel,
    SetCredential(Option<ProviderCredential>),
    ClearCredential,
    SetModelRow(String, ModelRowPatch),
    RemoveModelRow(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoreError {
    InvalidRequest,
    InvalidDocument,
    BuiltIn,
    ProjectOverride,
    AlreadyExists,
    NotFound,
    LegacyReadOnly,
    CredentialUnavailable,
}

impl StoreError {
    pub fn code(self) -> &'static str {
        match self {
            Self::InvalidRequest => "provider_invalid_request",
            Self::InvalidDocument => "provider_invalid_settings",
            Self::BuiltIn => "provider_builtin_read_only",
            Self::ProjectOverride => PROJECT_OVERRIDE,
            Self::AlreadyExists => "provider_already_exists",
            Self::NotFound => "provider_not_found",
            Self::LegacyReadOnly => LEGACY_READ_ONLY,
            Self::CredentialUnavailable => "provider_credential_unavailable",
        }
    }

    pub fn reason(self) -> &'static str {
        match self {
            Self::InvalidRequest => "Invalid provider request",
            Self::InvalidDocument => "Invalid model provider settings",
            Self::BuiltIn => "Built-in providers cannot be changed",
            Self::ProjectOverride => "Edit the workspace settings file to change this provider",
            Self::AlreadyExists => "Provider already exists",
            Self::NotFound => "Provider does not exist",
            Self::LegacyReadOnly => "Migrate the legacy provider before editing it",
            Self::CredentialUnavailable => "Protected credential storage is unavailable",
        }
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum ProviderSource {
    User,
    Project,
    Legacy,
}

#[derive(Serialize)]
pub struct ProviderSummary {
    provider_id: String,
    api_base_url: Option<String>,
    protocol: String,
    retry: Option<ProviderRetry>,
    main_model: Option<String>,
    disabled: bool,
    credential_configured: bool,
    source: ProviderSource,
    readonly: bool,
    readonly_reason: Option<&'static str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CandidateUnavailable {
    Disabled,
    ProtocolUnregistered,
    MissingAddress,
    InvalidAddress,
    MissingModel,
    MissingCredential,
    Unavailable,
}

impl CandidateUnavailable {
    pub fn code(self) -> &'static str {
        match self {
            Self::Disabled => "provider_disabled",
            Self::ProtocolUnregistered => "PROTOCOL_PROFILE_UNREGISTERED",
            Self::MissingAddress => "provider_missing_address",
            Self::InvalidAddress => "provider_invalid_address",
            Self::MissingModel => "provider_missing_model",
            Self::MissingCredential => "provider_missing_credential",
            Self::Unavailable => "provider_unavailable",
        }
    }
}

#[derive(Clone)]
pub struct DeclaredCandidate {
    pub model_ids: Vec<String>,
    pub unavailable_reason: CandidateUnavailable,
    /// Provider metadata exposed in the model catalog.
    pub catalog: DeclaredProviderInfo,
    pub(super) model_names: BTreeMap<String, String>,
}

/// Public settings-derived catalog data. Credential values and custom headers stay private.
#[derive(Clone)]
pub struct DeclaredProviderInfo {
    /// Configured gateway base URL after validation.
    pub base_url: Option<String>,
    /// Protocol profile used to encode model requests.
    pub protocol: String,
    /// Provider-wide temperature default, when configured.
    pub temperature: Option<f64>,
    /// Provider-wide nucleus sampling default, when configured.
    pub top_p: Option<f64>,
    /// Settings field that identifies the credential source.
    pub credential_key: Option<&'static str>,
    /// Configured credential environment variable name, when valid.
    pub credential_env: Option<String>,
    /// Whether the declaration comes from workspace settings.
    pub project: bool,
    /// Whether provider management disallows editing this declaration.
    pub read_only: bool,
}

pub struct DeclaredCandidates {
    pub providers: BTreeMap<String, DeclaredCandidate>,
    pub legacy_provider_ids: BTreeSet<String>,
}

/// Build a public projection of one Settings layer.
pub fn declared_candidates(
    document: &Document,
    valid_base_url: impl Fn(&str) -> bool,
    has_environment_credential: impl Fn(&str) -> bool,
) -> Result<DeclaredCandidates, StoreError> {
    declared_candidates_with_profiles(
        document,
        valid_base_url,
        has_environment_credential,
        |profile| matches!(profile, "openai-chat" | "openai-responses"),
    )
}

/// Build the projection using the host's codec registry for profile availability.
pub fn declared_candidates_with_profiles(
    document: &Document,
    valid_base_url: impl Fn(&str) -> bool,
    has_environment_credential: impl Fn(&str) -> bool,
    profile_available: impl Fn(&str) -> bool,
) -> Result<DeclaredCandidates, StoreError> {
    let providers = custom_providers(document)?
        .into_iter()
        .flatten()
        .map(|(id, entry)| {
            let entry = entry.as_object().ok_or(StoreError::InvalidDocument)?;
            let main = nonblank(entry, "mainModel").filter(|id| valid_identifier(id));
            let mut seen = BTreeSet::new();
            let model_ids = main.map_or_else(Vec::new, |_| {
                ["mainModel", "smallModel", "deepModel", "vlModel"]
                    .into_iter()
                    .filter_map(|slot| nonblank(entry, slot))
                    .filter(|id| valid_identifier(id) && seen.insert(*id))
                    .map(str::to_owned)
                    .collect()
            });
            let unavailable_reason = unavailable_reason(
                entry,
                main,
                &valid_base_url,
                &has_environment_credential,
                &profile_available,
            );
            let model_names = configured_model_names(entry, "modelCapabilities");
            let credential_env = nonblank(entry, "apiKeyEnv")
                .filter(|name| {
                    name.bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                })
                .map(str::to_owned);
            let credential_key = ["encryptedApiKey", "apiKey"]
                .into_iter()
                .find(|key| nonblank(entry, key).is_some())
                .or(credential_env.as_ref().map(|_| "apiKeyEnv"));
            let number = |key| {
                entry
                    .get(key)
                    .and_then(SettingsValue::as_number)?
                    .as_str()
                    .parse()
                    .ok()
            };
            Ok((
                id.clone(),
                DeclaredCandidate {
                    model_ids,
                    unavailable_reason,
                    catalog: DeclaredProviderInfo {
                        base_url: nonblank(entry, "apiBaseUrl")
                            .filter(|url| valid_base_url(url))
                            .map(str::to_owned),
                        protocol: protocol(field(entry, "protocol")).to_owned(),
                        temperature: number("temperature"),
                        top_p: number("topP"),
                        credential_key,
                        credential_env,
                        project: false,
                        read_only: id.eq_ignore_ascii_case("w3"),
                    },
                    model_names,
                },
            ))
        })
        .collect::<Result<_, StoreError>>()?;
    let legacy_provider_ids = table(document, "providers")?
        .into_iter()
        .flat_map(Document::keys)
        .cloned()
        .collect();
    Ok(DeclaredCandidates {
        providers,
        legacy_provider_ids,
    })
}

fn unavailable_reason(
    entry: &Document,
    main: Option<&str>,
    valid_base_url: impl Fn(&str) -> bool,
    has_environment_credential: impl Fn(&str) -> bool,
    profile_available: impl Fn(&str) -> bool,
) -> CandidateUnavailable {
    if disabled(entry) {
        return CandidateUnavailable::Disabled;
    }
    if !profile_available(protocol(field(entry, "protocol"))) {
        return CandidateUnavailable::ProtocolUnregistered;
    }
    let Some(url) = nonblank(entry, "apiBaseUrl") else {
        return CandidateUnavailable::MissingAddress;
    };
    if !valid_base_url(url) {
        return CandidateUnavailable::InvalidAddress;
    }
    if main.is_none() {
        return CandidateUnavailable::MissingModel;
    }
    if ["encryptedApiKey", "apiKey"]
        .iter()
        .all(|key| nonblank(entry, key).is_none())
        && !nonblank(entry, "apiKeyEnv").is_some_and(has_environment_credential)
    {
        return CandidateUnavailable::MissingCredential;
    }
    CandidateUnavailable::Unavailable
}

pub fn summaries(
    user: &Document,
    project: Option<&Document>,
    valid_base_url: impl Fn(&str) -> bool,
) -> Result<Vec<ProviderSummary>, StoreError> {
    let mut merged = BTreeMap::new();
    for (document, source) in std::iter::once((user, ProviderSource::User))
        .chain(project.map(|d| (d, ProviderSource::Project)))
    {
        if let Some(legacy) = table(document, "providers")? {
            for (id, provider) in legacy {
                let provider = provider.as_object().ok_or(StoreError::InvalidDocument)?;
                let options = table(provider, "options")?;
                let main = table(provider, "models")?.and_then(|models| models.keys().next());
                merged.insert(
                    id,
                    ProviderSummary {
                        provider_id: id.clone(),
                        api_base_url: options
                            .and_then(|options| nonblank(options, "baseURL"))
                            .filter(|url| valid_base_url(url))
                            .map(str::to_owned),
                        protocol: "openai-chat".into(),
                        retry: None,
                        main_model: main.cloned(),
                        disabled: disabled(provider),
                        credential_configured: options
                            .and_then(|options| nonblank(options, "apiKey"))
                            .is_some(),
                        source: ProviderSource::Legacy,
                        readonly: true,
                        readonly_reason: Some(LEGACY_READ_ONLY),
                    },
                );
            }
        }
        if let Some(providers) = custom_providers(document)? {
            for (id, provider) in providers {
                let provider = provider.as_object().ok_or(StoreError::InvalidDocument)?;
                let readonly = matches!(source, ProviderSource::Project);
                merged.insert(
                    id,
                    ProviderSummary {
                        provider_id: id.clone(),
                        api_base_url: nonblank(provider, "apiBaseUrl")
                            .filter(|url| valid_base_url(url))
                            .map(str::to_owned),
                        protocol: protocol(field(provider, "protocol")).to_owned(),
                        retry: provider
                            .get("retry")
                            .and_then(|retry| serde_json::to_value(retry).ok())
                            .and_then(|retry| serde_json::from_value(retry).ok()),
                        main_model: nonblank(provider, "mainModel").map(str::to_owned),
                        disabled: disabled(provider),
                        credential_configured: ["encryptedApiKey", "apiKey"]
                            .iter()
                            .any(|key| nonblank(provider, key).is_some())
                            || (!readonly && nonblank(provider, "apiKeyEnv").is_some()),
                        source,
                        readonly,
                        readonly_reason: readonly.then_some(PROJECT_OVERRIDE),
                    },
                );
            }
        }
    }
    Ok(merged.into_values().collect())
}

/// Apply one change to an isolated draft. The host validates and publishes the resulting
/// deployment while it still holds the physical user file's write lock.
pub fn apply(
    user: &mut Document,
    project: Option<&Document>,
    provider_id: &str,
    mutation: ProviderMutation,
    valid_base_url: impl Fn(&str) -> bool,
    protect: impl Fn(&str) -> io::Result<String>,
) -> Result<(), StoreError> {
    if !valid_identifier(provider_id) || provider_id.contains(['/', '\\']) {
        return Err(StoreError::InvalidRequest);
    }
    if provider_id.eq_ignore_ascii_case("w3") {
        return Err(StoreError::BuiltIn);
    }
    if let Some(project) = project
        && (contains(custom_providers(project)?, provider_id)
            || contains(table(project, "providers")?, provider_id))
    {
        return Err(StoreError::ProjectOverride);
    }
    let current = contains(custom_providers(user)?, provider_id);
    let legacy = contains(table(user, "providers")?, provider_id);
    if matches!(&mutation, ProviderMutation::Add(_)) {
        if current || legacy {
            return Err(StoreError::AlreadyExists);
        }
    } else if !current {
        return Err(if legacy {
            StoreError::LegacyReadOnly
        } else {
            StoreError::NotFound
        });
    }

    let providers = table_mut(table_mut(user, "enterprise")?, "providers")?;
    match mutation {
        ProviderMutation::Add(patch) => {
            if patch.api_base_url.is_none() {
                return Err(StoreError::InvalidRequest);
            }
            let mut provider = Document::new();
            edit(&mut provider, patch, valid_base_url, protect)?;
            providers.insert(provider_id.to_owned(), SettingsValue::Object(provider));
        }
        ProviderMutation::Remove => {
            providers.remove(provider_id);
        }
        mutation => {
            let provider = providers
                .get_mut(provider_id)
                .and_then(SettingsValue::as_object_mut)
                .ok_or(StoreError::InvalidDocument)?;
            match mutation {
                ProviderMutation::Edit(patch) => edit(provider, patch, valid_base_url, protect)?,
                ProviderMutation::SetModel(model) => {
                    if !valid_identifier(&model) {
                        return Err(StoreError::InvalidRequest);
                    }
                    provider.insert("mainModel".into(), model.into());
                }
                ProviderMutation::ClearModel => {
                    provider.remove("mainModel");
                }
                ProviderMutation::SetCredential(credential) => {
                    credential_update(provider, credential, protect)?;
                }
                ProviderMutation::ClearCredential => {
                    provider.remove("apiKey");
                    provider.remove("encryptedApiKey");
                }
                ProviderMutation::SetModelRow(id, patch) => {
                    if !valid_identifier(&id)
                        || patch.context_window == Some(0)
                        || patch.max_output_tokens == Some(0)
                    {
                        return Err(StoreError::InvalidRequest);
                    }
                    if patch.context_window.is_none() && patch.max_output_tokens.is_none() {
                        return Ok(());
                    }
                    let models = table_mut(provider, "modelCapabilities")?;
                    let model = table_mut(models, &id)?;
                    if let Some(context_window) = patch.context_window {
                        model.insert("contextWindow".into(), context_window.into());
                    }
                    if let Some(max_output_tokens) = patch.max_output_tokens {
                        model.insert("maxOutputTokens".into(), max_output_tokens.into());
                    }
                }
                ProviderMutation::RemoveModelRow(id) => {
                    if !valid_identifier(&id) {
                        return Err(StoreError::InvalidRequest);
                    }
                    if provider.contains_key("modelCapabilities") {
                        table_mut(provider, "modelCapabilities")?.remove(&id);
                    }
                }
                ProviderMutation::Add(_) | ProviderMutation::Remove => unreachable!(),
            }
        }
    }
    Ok(())
}

fn edit(
    provider: &mut Document,
    patch: ProviderPatch,
    valid_base_url: impl Fn(&str) -> bool,
    protect: impl Fn(&str) -> io::Result<String>,
) -> Result<(), StoreError> {
    if let Some(url) = patch.api_base_url {
        if !valid_base_url(&url) {
            return Err(StoreError::InvalidRequest);
        }
        provider.insert("apiBaseUrl".into(), url.into());
    }
    if let Some(value) = patch.protocol.as_deref() {
        let value = protocol(Some(value));
        if !matches!(value, "openai-chat" | "openai-responses") {
            return Err(StoreError::InvalidRequest);
        }
        provider.insert("protocol".into(), value.into());
    }
    if let Some(retry) = patch.retry {
        let mut entry = Document::new();
        if let Some(enabled) = retry.enabled {
            entry.insert("enabled".into(), enabled.into());
        }
        if let Some(max_retries) = retry.max_retries {
            entry.insert("maxRetries".into(), max_retries.into());
        }
        provider.insert("retry".into(), SettingsValue::Object(entry));
    }
    match patch.disabled {
        Some(true) => {
            provider.insert("disabled".into(), true.into());
        }
        Some(false) => {
            provider.remove("disabled");
        }
        None => {}
    }
    credential_update(provider, patch.credential_ref, protect)
}

fn credential_update(
    provider: &mut Document,
    credential: Option<ProviderCredential>,
    protect: impl Fn(&str) -> io::Result<String>,
) -> Result<(), StoreError> {
    let Some(credential) = credential else {
        return Ok(());
    };
    let value = credential.0.as_str();
    if value.trim().is_empty() || value == MASKED_CREDENTIAL {
        return Ok(());
    }
    if value.chars().any(char::is_control) {
        return Err(StoreError::InvalidRequest);
    }
    let protected = protect(value).map_err(|_| StoreError::CredentialUnavailable)?;
    provider.remove("apiKey");
    provider.insert("encryptedApiKey".into(), protected.into());
    Ok(())
}

fn protocol(value: Option<&str>) -> &str {
    match value {
        None | Some("openai") => "openai-chat",
        Some(value) => value,
    }
}

fn field<'a>(document: &'a Document, key: &str) -> Option<&'a str> {
    document.get(key).and_then(SettingsValue::as_str)
}

fn nonblank<'a>(document: &'a Document, key: &str) -> Option<&'a str> {
    field(document, key).filter(|value| !value.trim().is_empty())
}

pub(super) fn model_display_name<'a>(
    document: &'a Document,
    provider_id: &str,
    model_id: &str,
) -> Option<&'a str> {
    let custom = custom_providers(document).ok().flatten();
    let models = if let Some(provider) = custom.and_then(|providers| providers.get(provider_id)) {
        table(provider.as_object()?, "modelCapabilities")
            .ok()
            .flatten()?
    } else {
        let providers = table(document, "providers").ok().flatten()?;
        let provider = providers.get(provider_id)?.as_object()?;
        table(provider, "models").ok().flatten()?
    };
    model_row_name(models.get(model_id)?)
}

fn model_row_name(row: &SettingsValue) -> Option<&str> {
    nonblank(row.as_object()?, "name").map(str::trim)
}

fn configured_model_names(provider: &Document, field: &str) -> BTreeMap<String, String> {
    table(provider, field)
        .ok()
        .flatten()
        .into_iter()
        .flatten()
        .filter_map(|(id, row)| Some((id.clone(), model_row_name(row)?.to_owned())))
        .collect()
}

pub(super) fn legacy_model_names(
    document: &Document,
) -> BTreeMap<String, BTreeMap<String, String>> {
    table(document, "providers")
        .ok()
        .flatten()
        .into_iter()
        .flatten()
        .filter_map(|(id, row)| {
            Some((
                id.clone(),
                configured_model_names(row.as_object()?, "models"),
            ))
        })
        .collect()
}

fn disabled(document: &Document) -> bool {
    document.get("disabled").and_then(SettingsValue::as_bool) == Some(true)
}

fn valid_identifier(value: &str) -> bool {
    !value.trim().is_empty() && !value.chars().any(char::is_control)
}

fn contains(table: Option<&Document>, key: &str) -> bool {
    table.is_some_and(|table| table.contains_key(key))
}

fn custom_providers(document: &Document) -> Result<Option<&Document>, StoreError> {
    match table(document, "enterprise")? {
        Some(enterprise) => table(enterprise, "providers"),
        None => Ok(None),
    }
}

fn table<'a>(document: &'a Document, key: &str) -> Result<Option<&'a Document>, StoreError> {
    document
        .get(key)
        .map(|value| value.as_object().ok_or(StoreError::InvalidDocument))
        .transpose()
}

fn table_mut<'a>(document: &'a mut Document, key: &str) -> Result<&'a mut Document, StoreError> {
    document
        .entry(key.to_owned())
        .or_insert_with(|| SettingsValue::Object(Document::new()))
        .as_object_mut()
        .ok_or(StoreError::InvalidDocument)
}
