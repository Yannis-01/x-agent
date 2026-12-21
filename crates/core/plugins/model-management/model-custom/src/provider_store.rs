//! Validate changes to the custom-provider section of a physical Settings document.

use configuration_and_feature_flags_contracts::settings::{Document, SettingsValue};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use zeroize::Zeroizing;

#[cfg(test)]
#[path = "../tests/unit/provider_store.rs"]
mod tests;

const PROJECT_OVERRIDE: &str = "provider_project_override";
const LEGACY_READ_ONLY: &str = "provider_legacy_read_only";
const MASKED_CREDENTIAL: &str = "******";

pub struct ProviderCredential(Zeroizing<String>);

impl From<String> for ProviderCredential {
    fn from(value: String) -> Self {
        Self(Zeroizing::new(value))
    }
}

impl<'de> Deserialize<'de> for ProviderCredential {
    fn deserialize<D: serde::Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        String::deserialize(input).map(|value| Self(Zeroizing::new(value)))
    }
}

// 配置文件允许用数字 0 显式关闭重试。非零次数仍须写在 maxRetries 中。
#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum RetryValue {
    Number(u32),
    Options {
        enabled: Option<bool>,
        #[serde(rename = "maxRetries")]
        max_retries: Option<u32>,
    },
}

impl TryFrom<RetryValue> for ProviderRetry {
    type Error = &'static str;

    fn try_from(value: RetryValue) -> Result<Self, Self::Error> {
        match value {
            RetryValue::Number(0) => Ok(Self {
                enabled: None,
                max_retries: Some(0),
            }),
            RetryValue::Number(_) => Err("expected retry options or zero"),
            RetryValue::Options {
                enabled,
                max_retries,
            } => Ok(Self {
                enabled,
                max_retries,
            }),
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", try_from = "RetryValue")]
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
    #[serde(rename = "extraBody")]
    pub extra_body: Option<Document>,
    #[serde(rename = "extraMetadata")]
    pub extra_metadata: Option<Document>,
    #[serde(rename = "metadataPassthrough")]
    pub metadata_passthrough: Option<bool>,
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
    ClearAllCredentials,
    SetModelRow(String, ModelRowPatch),
    RemoveModelRow(String),
    Configure {
        create: bool,
        patch: ProviderPatch,
        name: Option<String>,
        models: BTreeMap<String, Document>,
    },
    ConfigureModel {
        id: String,
        fields: Document,
        add: bool,
    },
    RenameModel {
        previous: String,
        id: String,
        fields: Document,
    },
    DeleteModel(String),
}

const MODEL_SLOTS: [&str; 4] = ["mainModel", "smallModel", "deepModel", "vlModel"];

impl ProviderSummary {
    pub fn credential_status(&self, id: &str) -> Option<bool> {
        (self.provider_id == id).then_some(self.credential_configured)
    }
}

fn model_list<'a>(provider: &'a Document, field: &str) -> impl Iterator<Item = &'a str> {
    provider
        .get(field)
        .into_iter()
        .flat_map(|value| match value {
            SettingsValue::Array(items) => items.as_slice(),
            _ => &[],
        })
        .filter_map(SettingsValue::as_str)
}

fn set_model_list(provider: &mut Document, field: &str, ids: BTreeSet<String>) {
    if ids.is_empty() {
        provider.remove(field);
    } else {
        provider.insert(
            field.into(),
            SettingsValue::Array(ids.into_iter().map(Into::into).collect()),
        );
    }
}

fn configure_model(
    provider: &mut Document,
    id: &str,
    mut fields: Document,
    add: bool,
    known: impl FnOnce(&str) -> bool,
) -> Result<(), StoreError> {
    if !valid_identifier(id) {
        return Err(StoreError::InvalidRequest);
    }
    let mut configured: BTreeSet<_> = model_list(provider, "configuredModels")
        .map(str::to_owned)
        .collect();
    let exists = configured.contains(id) || model_in_slot(provider, id) || known(id);
    if add && exists {
        return Err(StoreError::AlreadyExists);
    }
    if !add && !exists {
        return Err(StoreError::NotFound);
    }
    // Legacy clients rename by deleting the old model and then adding the new one.
    // Treat a name equal to a previously deleted ID as the old default name.
    if add
        && nonblank(&fields, "name").is_some_and(|name| {
            let name = name.trim();
            name != id
                && !configured.contains(name)
                && !model_in_slot(provider, name)
                && model_list(provider, "excludedModels").any(|excluded| excluded == name)
        })
    {
        fields.insert("name".into(), id.to_owned().into());
    }
    configured.insert(id.to_owned());
    set_model_list(provider, "configuredModels", configured);
    let excluded = model_list(provider, "excludedModels")
        .filter(|value| *value != id)
        .map(str::to_owned)
        .collect();
    set_model_list(provider, "excludedModels", excluded);
    let row = table_mut(table_mut(provider, "modelCapabilities")?, id)?;
    row.extend(fields);
    let token_limit = |key| {
        row.get(key)
            .and_then(SettingsValue::as_number)
            .and_then(|value| value.as_str().parse::<u32>().ok())
    };
    if let (Some(context), Some(output)) =
        (token_limit("contextWindow"), token_limit("maxOutputTokens"))
        && context < output
    {
        return Err(StoreError::InvalidRequest);
    }
    if nonblank(provider, "mainModel").is_none() {
        provider.insert("mainModel".into(), id.to_owned().into());
    }
    Ok(())
}

fn model_in_slot(provider: &Document, id: &str) -> bool {
    MODEL_SLOTS
        .iter()
        .any(|slot| field(provider, slot) == Some(id))
}

fn rename_model(
    provider: &mut Document,
    previous: &str,
    id: &str,
    fields: Document,
    known: impl Fn(&str) -> bool,
) -> Result<(), StoreError> {
    if !valid_identifier(previous) || !valid_identifier(id) {
        return Err(StoreError::InvalidRequest);
    }
    let exists = |candidate: &str| {
        model_in_slot(provider, candidate)
            || model_list(provider, "configuredModels").any(|model| model == candidate)
            || known(candidate)
    };
    if !exists(previous) {
        return Err(StoreError::NotFound);
    }
    if exists(id) {
        return Err(StoreError::AlreadyExists);
    }

    let mut renamed = provider.clone();
    for map in ["modelCapabilities", "modelDefaults"] {
        if renamed.contains_key(map) {
            let rows = table_mut(&mut renamed, map)?;
            if rows.contains_key(id) {
                return Err(StoreError::AlreadyExists);
            }
            if let Some(row) = rows.remove(previous) {
                rows.insert(id.to_owned(), row);
            }
        }
    }
    let row = table_mut(table_mut(&mut renamed, "modelCapabilities")?, id)?;
    if nonblank(row, "name").is_none_or(|name| name.trim() == previous) {
        row.insert("name".into(), id.to_owned().into());
    }
    for slot in MODEL_SLOTS {
        if field(&renamed, slot) == Some(previous) {
            renamed.insert(slot.into(), id.to_owned().into());
        }
    }
    let configured = model_list(&renamed, "configuredModels")
        .filter(|model| *model != previous)
        .map(str::to_owned)
        .collect();
    set_model_list(&mut renamed, "configuredModels", configured);
    let mut excluded: BTreeSet<_> = model_list(&renamed, "excludedModels")
        .map(str::to_owned)
        .collect();
    excluded.insert(previous.to_owned());
    set_model_list(&mut renamed, "excludedModels", excluded);
    configure_model(&mut renamed, id, fields, false, |_| true)?;
    *provider = renamed;
    Ok(())
}

fn delete_model(
    provider: &mut Document,
    id: &str,
    known: impl FnOnce(&str) -> bool,
) -> Result<(), StoreError> {
    if !valid_identifier(id) {
        return Err(StoreError::InvalidRequest);
    }
    if !model_in_slot(provider, id)
        && !model_list(provider, "configuredModels").any(|value| value == id)
        && !known(id)
    {
        return Err(StoreError::NotFound);
    }
    let configured = model_list(provider, "configuredModels")
        .filter(|value| *value != id)
        .map(str::to_owned)
        .collect();
    set_model_list(provider, "configuredModels", configured);
    for slot in MODEL_SLOTS {
        if field(provider, slot) == Some(id) {
            provider.remove(slot);
        }
    }
    if nonblank(provider, "mainModel").is_none() {
        let next = model_list(provider, "configuredModels")
            .next()
            .or_else(|| {
                MODEL_SLOTS
                    .into_iter()
                    .skip(1)
                    .find_map(|slot| nonblank(provider, slot))
            })
            .map(str::to_owned);
        if let Some(next) = next {
            provider.insert("mainModel".into(), next.into());
        }
    }
    for field in ["modelCapabilities", "modelDefaults"] {
        if provider.contains_key(field) {
            table_mut(provider, field)?.remove(id);
        }
    }
    let mut excluded: BTreeSet<_> = model_list(provider, "excludedModels")
        .map(str::to_owned)
        .collect();
    excluded.insert(id.to_owned());
    set_model_list(provider, "excludedModels", excluded);
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoreError {
    InvalidRequest,
    InvalidDocument,
    BuiltIn,
    ProjectOverride,
    /// The requested provider is supplied by read-only startup settings.
    FlagOverride,
    AlreadyExists,
    NotFound,
    LegacyReadOnly,
}

impl StoreError {
    pub fn code(self) -> &'static str {
        match self {
            Self::InvalidRequest => "provider_invalid_request",
            Self::InvalidDocument => "provider_invalid_settings",
            Self::BuiltIn => "provider_builtin_read_only",
            Self::ProjectOverride => PROJECT_OVERRIDE,
            Self::FlagOverride => "provider_flag_override",
            Self::AlreadyExists => "provider_already_exists",
            Self::NotFound => "provider_not_found",
            Self::LegacyReadOnly => LEGACY_READ_ONLY,
        }
    }

    pub fn reason(self) -> &'static str {
        match self {
            Self::InvalidRequest => "Invalid provider request",
            Self::InvalidDocument => "Invalid model provider settings",
            Self::BuiltIn => "Built-in providers cannot be changed",
            Self::FlagOverride => "Providers from startup settings are read-only",
            Self::ProjectOverride => "Edit the workspace settings file to change this provider",
            Self::AlreadyExists => "Provider already exists",
            Self::NotFound => "Provider does not exist",
            Self::LegacyReadOnly => "Migrate the legacy provider before editing it",
        }
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum ProviderSource {
    Flag,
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
    pub model_names: BTreeMap<String, String>,
    pub name: String,
    pub base_url: Option<String>,
    pub credential_configured: bool,
    pub read_only: bool,
}

impl From<DeclaredCandidate> for model_selection_contracts::DeclaredProviderRead {
    fn from(entry: DeclaredCandidate) -> Self {
        use model_selection_contracts::DeclaredUnavailable;
        let unavailable = match entry.unavailable_reason {
            CandidateUnavailable::Disabled => DeclaredUnavailable::Disabled,
            CandidateUnavailable::MissingCredential => DeclaredUnavailable::MissingCredential,
            CandidateUnavailable::MissingModel => DeclaredUnavailable::MissingModel,
            _ => DeclaredUnavailable::Other,
        };
        Self {
            name: entry.name,
            model_ids: entry.model_ids,
            model_names: entry.model_names,
            base_url: entry.base_url,
            credential_configured: entry.credential_configured,
            read_only: entry.read_only,
            unavailable,
        }
    }
}

pub struct DeclaredCandidates {
    pub providers: BTreeMap<String, DeclaredCandidate>,
    pub legacy_provider_ids: BTreeSet<String>,
}

/// Describe provider configuration using the host's codec registry without exposing credential values.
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
                MODEL_SLOTS
                    .into_iter()
                    .filter_map(|slot| nonblank(entry, slot))
                    .chain(model_list(entry, "configuredModels"))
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
            Ok((
                id.clone(),
                DeclaredCandidate {
                    model_ids,
                    unavailable_reason,
                    model_names,
                    name: nonblank(entry, "name").unwrap_or(id).to_owned(),
                    base_url: nonblank(entry, "apiBaseUrl")
                        .filter(|url| valid_base_url(url))
                        .map(str::to_owned),
                    credential_configured: ["apiKey", "encryptedApiKey"]
                        .into_iter()
                        .any(|key| nonblank(entry, key).is_some())
                        || nonblank(entry, "apiKeyEnv").is_some_and(&has_environment_credential),
                    read_only: false,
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

impl ProviderSummary {
    pub(super) fn mark_flag(&mut self, ids: &BTreeSet<String>) {
        if ids.contains(&self.provider_id) {
            self.source = ProviderSource::Flag;
            self.readonly = true;
            self.readonly_reason = Some(StoreError::FlagOverride.code());
        }
    }
}

/// IDs in the transient layer shadow either format of the same provider.
pub(super) fn provider_ids(document: &Document) -> Result<BTreeSet<String>, StoreError> {
    Ok([table(document, "providers")?, custom_providers(document)?]
        .into_iter()
        .flatten()
        .flat_map(|map| map.keys().cloned())
        .collect())
}

pub(super) fn remove_providers(document: &mut Document, ids: &BTreeSet<String>) {
    if ids.is_empty() {
        return;
    }
    let remove = |map: &mut Document| {
        if let Some(providers) = map
            .get_mut("providers")
            .and_then(SettingsValue::as_object_mut)
        {
            providers.retain(|id, _| !ids.contains(id));
        }
    };
    remove(document);
    if let Some(enterprise) = document
        .get_mut("enterprise")
        .and_then(SettingsValue::as_object_mut)
    {
        remove(enterprise);
    }
}

pub(super) fn overlay_providers(
    document: &mut Document,
    flag: &Document,
) -> Result<(), StoreError> {
    if let Some(legacy) = table(flag, "providers")? {
        table_mut(document, "providers")?.extend(legacy.clone());
    }
    if let Some(enterprise) = table(flag, "enterprise")? {
        let target = table_mut(document, "enterprise")?;
        for key in ["providers", "modelCapabilities"] {
            if let Some(entries) = table(enterprise, key)? {
                table_mut(target, key)?.extend(entries.clone());
            }
        }
    }
    Ok(())
}

/// Offline projection for callers that only need configured model identifiers.
pub struct ConfiguredProvider {
    pub id: String,
    pub models: Vec<String>,
    pub default_model: Option<String>,
    pub unavailable_reason: Option<&'static str>,
}

pub fn configured_models(
    user: &Document,
    policy: crate::ProviderManagementPolicy,
) -> std::io::Result<Vec<ConfiguredProvider>> {
    let mut declared = crate::management::declarations(user, true, &policy)?;
    let summaries = summaries(user, None, policy.valid_base_url)
        .map_err(|_| std::io::Error::other("could not inspect provider settings"))?;
    Ok(summaries
        .into_iter()
        .map(|summary| {
            let id = summary.provider_id;
            let (models, unavailable_reason) = match declared.providers.remove(&id) {
                Some(entry) => {
                    let reason = entry.unavailable_reason;
                    (
                        entry.model_ids,
                        (reason != CandidateUnavailable::Unavailable).then(|| reason.code()),
                    )
                }
                None => {
                    let models = user
                        .get("providers")
                        .and_then(SettingsValue::as_object)
                        .and_then(|providers| providers.get(&id))
                        .and_then(SettingsValue::as_object)
                        .and_then(|provider| provider.get("models"))
                        .and_then(SettingsValue::as_object)
                        .into_iter()
                        .flat_map(Document::keys)
                        .filter(|id| valid_identifier(id))
                        .cloned()
                        .collect();
                    (models, summary.readonly_reason)
                }
            };
            ConfiguredProvider {
                id,
                models,
                default_model: summary.main_model,
                unavailable_reason,
            }
        })
        .collect())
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
        let valid_base_url = |url: &str| {
            (!matches!(source, ProviderSource::Project)
                || agent_model_inference_support::gateway_address::parse_gateway_uri(url, false)
                    .is_some())
                && valid_base_url(url)
        };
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
    known_model: impl Fn(&str) -> bool,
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
    if matches!(
        &mutation,
        ProviderMutation::Add(_) | ProviderMutation::Configure { create: true, .. }
    ) {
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
        ProviderMutation::Configure {
            create,
            patch,
            name,
            models,
        } => {
            if create {
                if patch.api_base_url.is_none() {
                    return Err(StoreError::InvalidRequest);
                }
                providers.insert(
                    provider_id.to_owned(),
                    SettingsValue::Object(Document::new()),
                );
            }
            let provider = table_mut(providers, provider_id)?;
            edit(provider, patch, valid_base_url)?;
            if let Some(name) = name {
                provider.insert("name".into(), name.into());
            }
            for (id, fields) in models {
                configure_model(provider, &id, fields, true, |_| false)?;
            }
        }
        ProviderMutation::Add(patch) => {
            if patch.api_base_url.is_none() {
                return Err(StoreError::InvalidRequest);
            }
            let mut provider = Document::new();
            edit(&mut provider, patch, valid_base_url)?;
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
                ProviderMutation::Edit(patch) => edit(provider, patch, valid_base_url)?,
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
                    credential_update(provider, credential)?;
                }
                ProviderMutation::ClearCredential | ProviderMutation::ClearAllCredentials => {
                    provider.remove("apiKey");
                    provider.remove("encryptedApiKey");
                    if matches!(mutation, ProviderMutation::ClearAllCredentials) {
                        provider.remove("apiKeyEnv");
                    }
                }
                ProviderMutation::ConfigureModel { id, fields, add } => {
                    configure_model(provider, &id, fields, add, known_model)?
                }
                ProviderMutation::RenameModel {
                    previous,
                    id,
                    fields,
                } => {
                    rename_model(provider, &previous, &id, fields, known_model)?;
                    if field(user, "provider") == Some(provider_id)
                        && field(user, "model") == Some(previous.as_str())
                    {
                        user.insert("model".into(), id.into());
                    }
                }
                ProviderMutation::DeleteModel(id) => delete_model(provider, &id, known_model)?,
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
                ProviderMutation::Add(_)
                | ProviderMutation::Remove
                | ProviderMutation::Configure { .. } => unreachable!(),
            }
        }
    }
    Ok(())
}

fn edit(
    provider: &mut Document,
    patch: ProviderPatch,
    valid_base_url: impl Fn(&str) -> bool,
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
    for (key, value) in [
        ("extraBody", patch.extra_body),
        ("extraMetadata", patch.extra_metadata),
    ] {
        if let Some(fields) = value {
            provider.insert(key.into(), SettingsValue::Object(fields));
        }
    }
    if let Some(enabled) = patch.metadata_passthrough {
        provider.insert("metadataPassthrough".into(), enabled.into());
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
    credential_update(provider, patch.credential_ref)
}

fn credential_update(
    provider: &mut Document,
    credential: Option<ProviderCredential>,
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
    provider.remove("encryptedApiKey");
    provider.insert("apiKey".into(), value.to_owned().into());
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
