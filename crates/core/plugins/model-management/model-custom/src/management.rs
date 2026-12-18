//! Publication of Settings-backed custom model registrations.

use crate::{
    CustomModels, ProviderRegistration, SettingsModelConnections,
    provider_store::{
        self, DeclaredCandidate, DeclaredCandidates, ProviderMutation, ProviderSummary, StoreError,
    },
};
use agent_model_inference_support::gateway_address::parse_gateway_uri;
use configuration_and_feature_flags_contracts::settings::{Document, SettingsError};
use core_contracts::{ModelRef, ModelRouteScope};
use model_access_contracts::services::LlmRuntime;
use std::{
    collections::BTreeMap,
    io,
    sync::{Arc, Mutex},
};

/// Exclusive access to the user Settings for one publication transaction.
pub trait LockedProviderSettings {
    fn document(&self) -> Option<&Document>;
    fn commit(&mut self, draft: Document) -> Result<(), SettingsError>;
    fn read_committed(&self) -> Result<Option<Document>, SettingsError>;
}

impl LockedProviderSettings for Box<dyn LockedProviderSettings + Send> {
    fn document(&self) -> Option<&Document> {
        (**self).document()
    }

    fn commit(&mut self, draft: Document) -> Result<(), SettingsError> {
        (**self).commit(draft)
    }

    fn read_committed(&self) -> Result<Option<Document>, SettingsError> {
        (**self).read_committed()
    }
}

pub struct ProviderManagementPolicy {
    pub valid_base_url: fn(&str) -> bool,
    pub has_environment_credential: fn(&str) -> bool,
    pub profile_available: fn(&str) -> bool,
    pub protect_credential: fn(&str) -> io::Result<String>,
}

#[derive(Debug)]
pub enum ProviderManagementError {
    Unavailable,
    Mutation(StoreError),
    InvalidSettings,
    ProjectChanged,
    PublishFailed,
}

pub struct ProviderManagement {
    layers: StartupLayers,
    policy: ProviderManagementPolicy,
    published: Mutex<PublishedSettings>,
}

#[derive(Default)]
struct StartupLayers {
    additional: Document,
    flag: Document,
    ids: std::collections::BTreeSet<String>,
}

fn selectors(target: &mut Document, source: &Document) {
    for key in ["model", "provider"] {
        if let Some(value) = source
            .get(key)
            .and_then(|v| v.as_str())
            .filter(|v| !v.trim().is_empty())
        {
            target.insert(key.into(), value.into());
        }
    }
}

impl StartupLayers {
    fn apply_selectors(&self, document: &mut Document) {
        selectors(document, &self.additional);
        selectors(document, &self.flag);
    }

    // Never pass the result to commit. The physical draft must contain only user settings.
    fn deployment(&self, mut user: Document) -> io::Result<Document> {
        self.apply_selectors(&mut user);
        provider_store::remove_providers(&mut user, &self.ids);
        provider_store::overlay_providers(&mut user, &self.flag)
            .map_err(|_| io::Error::other("invalid startup provider settings"))?;
        Ok(user)
    }

    fn declarations(
        &self,
        document: &Document,
        policy: &ProviderManagementPolicy,
    ) -> io::Result<DeclaredCandidates> {
        let mut declared = declarations(document, true, policy)?;
        for (id, provider) in &mut declared.providers {
            provider.read_only = self.ids.contains(id);
        }
        Ok(declared)
    }
}

struct PublishedSettings {
    document: Document,
    declared: DeclaredCandidates,
    projects: BTreeMap<ModelRouteScope, DeclaredCandidates>,
    publication_pending: bool,
}

impl ProviderManagement {
    pub fn new(document: Document, policy: ProviderManagementPolicy) -> io::Result<Self> {
        Self::with_startup_layers(document, policy, Document::new(), Document::new())
    }

    /// Apply additional selectors and read-only startup overrides without changing
    /// the user document used for subsequent provider edits.
    pub fn with_startup_layers(
        user: Document,
        policy: ProviderManagementPolicy,
        additional: Document,
        flag: Document,
    ) -> io::Result<Self> {
        let ids = provider_store::provider_ids(&flag)
            .map_err(|_| io::Error::other("invalid startup provider settings"))?;
        let layers = StartupLayers {
            additional,
            flag,
            ids,
        };
        let document = layers.deployment(user)?;
        let declared = layers.declarations(&document, &policy)?;
        Ok(Self {
            layers,
            policy,
            published: Mutex::new(PublishedSettings {
                document,
                declared,
                projects: BTreeMap::new(),
                publication_pending: false,
            }),
        })
    }

    /// Reconcile an accepted Settings snapshot under the same publication lock as
    /// provider mutations. Never write a projection back to the physical file.
    pub fn reload_user(
        &self,
        read: impl FnOnce() -> io::Result<Option<Document>>,
        connections: SettingsModelConnections,
        custom: &CustomModels,
        runtime: &LlmRuntime,
    ) -> io::Result<()> {
        let mut current = self
            .published
            .lock()
            .map_err(|_| io::Error::other("model settings unavailable"))?;
        let next = self.layers.deployment(read()?.unwrap_or_default())?;
        if current.document == next && !current.publication_pending {
            return Ok(());
        }
        let declared = self.layers.declarations(&next, &self.policy)?;
        let routes_changed = ["enterprise", "providers"]
            .iter()
            .any(|key| current.document.get(*key) != next.get(*key));
        if routes_changed || current.publication_pending {
            let (default, registrations) = connections.prepare_user(Some(&next))?.map_or_else(
                || (None, Vec::new()),
                |(model, providers)| (Some(model), providers),
            );
            custom.replace_deployment(runtime, default, registrations)?;
        }
        current.document = next;
        current.declared = declared;
        current.publication_pending = false;
        Ok(())
    }

    /// Reapply startup precedence without changing the provider registry.
    pub(crate) fn refresh_selection(&self, mut effective: Document) -> io::Result<()> {
        self.layers.apply_selectors(&mut effective);
        let mut published = self
            .published
            .lock()
            .map_err(|_| io::Error::other("model settings unavailable"))?;
        selectors(&mut published.document, &effective);
        Ok(())
    }

    /// Resolve the configured ID against the live, authorized directory on each
    /// initialization. A late registration can satisfy it without rewriting settings.
    pub fn settings_default(
        &self,
        catalog: &LlmRuntime,
        scope: Option<&ModelRouteScope>,
    ) -> Result<Option<ModelRef>, ProviderManagementError> {
        let (model, hint) = {
            let published = self
                .published
                .lock()
                .map_err(|_| ProviderManagementError::Unavailable)?;
            let doc = &published.document;
            let field = |key: &str| {
                doc.get(key)
                    .and_then(|v| v.as_str())
                    .filter(|v| !v.trim().is_empty())
                    .map(str::to_owned)
            };
            let Some(model_id) = field("model") else {
                return Ok(None);
            };
            let hint = doc
                .get("enterprise")
                .and_then(|v| v.as_object())
                .and_then(|v| v.get("activeProvider"))
                .and_then(|v| v.as_str())
                .map(str::to_owned);
            (
                ModelRef {
                    provider_id: field("provider"),
                    model_id,
                },
                hint,
            )
        };
        Ok(crate::settings::resolve_published_choice(
            catalog,
            scope,
            model,
            hint.as_deref(),
        ))
    }

    /// Prepare the default model and provider routes from one published snapshot.
    pub fn prepare_deployment(
        &self,
        connections: SettingsModelConnections,
    ) -> io::Result<Option<(ModelRef, Vec<ProviderRegistration>)>> {
        let published = self
            .published
            .lock()
            .map_err(|_| io::Error::other("model settings unavailable"))?;
        connections.prepare_user(Some(&published.document))
    }

    /// Project-only setups start with an empty deployment and no selected route.
    pub fn startup_routes(
        &self,
        connections: SettingsModelConnections,
    ) -> io::Result<(ModelRef, Vec<ProviderRegistration>)> {
        Ok(self.prepare_deployment(connections)?.unwrap_or_else(|| {
            (
                ModelRef {
                    provider_id: None,
                    model_id: String::new(),
                },
                Vec::new(),
            )
        }))
    }

    /// The scoped registration contains only local providers. A selector can
    /// refer to a deployment route without copying any of its credentials.
    pub fn project_inputs(
        &self,
        shared: Document,
        local: Option<Document>,
    ) -> io::Result<Option<Document>> {
        let mut project = local.unwrap_or_default();
        // Reject malformed local selectors before falling back to a lower layer.
        // Keep the last published snapshot intact on a failed reload.
        for key in ["model", "provider"] {
            if project
                .get(key)
                .is_some_and(|v| !v.is_null() && v.as_str().is_none())
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid local model selector",
                ));
            }
        }
        provider_store::remove_providers(&mut project, &self.layers.ids);
        let mut overrides = Document::new();
        selectors(&mut overrides, &shared);
        selectors(&mut overrides, &project);
        project.remove("model");
        project.remove("provider");
        if !overrides.is_empty() {
            let published = self
                .published
                .lock()
                .map_err(|_| io::Error::other("model settings unavailable"))?;
            selectors(&mut project, &published.document);
            selectors(&mut project, &overrides);
            selectors(&mut project, &self.layers.flag);
        }
        Ok((!project.is_empty()).then_some(project))
    }

    /// Commit diagnostics only when the corresponding scoped routes publish.
    pub fn publish_project(
        &self,
        scope: &ModelRouteScope,
        document: Option<&Document>,
        publish_routes: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        let declared = document
            .map(|document| declarations(document, false, &self.policy))
            .transpose()?;
        let mut published = self
            .published
            .lock()
            .map_err(|_| io::Error::other("provider publication is unavailable"))?;
        publish_routes()?;
        if let Some(declared) = declared {
            published.projects.insert(scope.clone(), declared);
        } else {
            published.projects.remove(scope);
        }
        Ok(())
    }

    pub fn with_catalog_declarations<T>(
        &self,
        scope: Option<&ModelRouteScope>,
        project: impl FnOnce(BTreeMap<String, DeclaredCandidate>) -> T,
    ) -> io::Result<T> {
        let published = self
            .published
            .lock()
            .map_err(|_| io::Error::other("provider publication is unavailable"))?;
        let mut declared = published.declared.providers.clone();
        if let Some(overlay) = scope.and_then(|scope| published.projects.get(scope)) {
            declared.retain(|id, _| !overlay.legacy_provider_ids.contains(id));
            declared.extend(overlay.providers.clone());
        }
        Ok(project(declared))
    }

    pub fn probe_unavailable_reason(
        &self,
        scope: Option<&ModelRouteScope>,
        provider_id: &str,
    ) -> &'static str {
        self.with_catalog_declarations(scope, |declared| {
            declared
                .get(provider_id)
                .map_or("provider_not_found", |entry| {
                    entry.unavailable_reason.code()
                })
        })
        .unwrap_or("provider_unavailable")
    }

    /// 查询指定模型在有效项目配置或全局配置中的显示名称。
    pub fn model_display_name(
        &self,
        scope: Option<&ModelRouteScope>,
        model: &ModelRef,
    ) -> io::Result<Option<String>> {
        // 省略接入标识的引用尚未绑定到具体接入，这里没有可查询的键。
        let Some(provider_id) = model.provider_id.as_deref() else {
            return Ok(None);
        };
        let published = self
            .published
            .lock()
            .map_err(|_| io::Error::other("provider publication is unavailable"))?;
        if let Some(project) = scope.and_then(|scope| published.projects.get(scope)) {
            if let Some(provider) = project.providers.get(provider_id) {
                return Ok(provider.model_names.get(&model.model_id).cloned());
            }
            if project.legacy_provider_ids.contains(provider_id) {
                return Ok(None);
            }
        }
        Ok(
            provider_store::model_display_name(&published.document, provider_id, &model.model_id)
                .map(str::to_owned),
        )
    }

    /// 从同一份已发布配置中获取作用域内按接入和模型 ID 索引的显示名称。
    pub fn model_display_names(
        &self,
        scope: &ModelRouteScope,
    ) -> io::Result<BTreeMap<String, BTreeMap<String, String>>> {
        let published = self
            .published
            .lock()
            .map_err(|_| io::Error::other("provider publication is unavailable"))?;
        let mut names = provider_store::legacy_model_names(&published.document);
        for (id, provider) in &published.declared.providers {
            names.insert(id.clone(), provider.model_names.clone());
        }
        if let Some(project) = published.projects.get(scope) {
            for id in &project.legacy_provider_ids {
                names.remove(id);
            }
            for (id, provider) in &project.providers {
                names.insert(id.clone(), provider.model_names.clone());
            }
        }
        Ok(names)
    }

    pub fn list(
        &self,
        project_document: impl FnOnce() -> Result<Option<Document>, SettingsError>,
    ) -> Result<Vec<ProviderSummary>, ProviderManagementError> {
        use ProviderManagementError::{Mutation, Unavailable};

        let published = self.published.lock().map_err(|_| Unavailable)?;
        let mut project = project_document().map_err(|_| Unavailable)?;
        if let Some(project) = &mut project {
            provider_store::remove_providers(project, &self.layers.ids);
        }
        let mut summaries = provider_store::summaries(
            &published.document,
            project.as_ref(),
            self.policy.valid_base_url,
        )
        .map_err(Mutation)?;
        for summary in &mut summaries {
            summary.mark_flag(&self.layers.ids);
        }
        Ok(summaries)
    }

    /// Commits user Settings, publishes the resulting routes, and restores discovery.
    pub async fn apply_and_publish<L: LockedProviderSettings + Send + 'static>(
        self: Arc<Self>,
        custom: Arc<CustomModels>,
        catalog: Arc<LlmRuntime>,
        connections: SettingsModelConnections,
        change: (String, ProviderMutation),
        lock_user_settings: impl FnOnce() -> Result<L, SettingsError> + Send + 'static,
        project_document: impl Fn() -> Result<Option<Document>, SettingsError> + Send + 'static,
    ) -> Result<(), ProviderManagementError> {
        let active_custom = custom.clone();
        let (provider_id, mutation) = change;
        tokio::task::spawn_blocking(move || {
            self.apply(
                lock_user_settings,
                project_document,
                (&provider_id, mutation),
                Some(&catalog),
                |document| {
                    Ok(match connections.prepare_user(Some(document))? {
                        Some((model, registrations)) => (Some(model), registrations),
                        None => (None, Vec::new()),
                    })
                },
                |default, registrations| {
                    active_custom.replace_deployment(&catalog, default, registrations)
                },
            )
        })
        .await
        .map_err(|_| ProviderManagementError::Unavailable)??;
        custom.restore_catalogs().await;
        Ok(())
    }

    pub fn apply<L: LockedProviderSettings>(
        &self,
        lock_user_settings: impl FnOnce() -> Result<L, SettingsError>,
        project_document: impl Fn() -> Result<Option<Document>, SettingsError>,
        change: (&str, ProviderMutation),
        catalog: Option<&LlmRuntime>,
        prepare: impl Fn(&Document) -> io::Result<(Option<ModelRef>, Vec<ProviderRegistration>)>,
        publish: impl Fn(Option<ModelRef>, Vec<ProviderRegistration>) -> io::Result<()>,
    ) -> Result<(), ProviderManagementError> {
        use ProviderManagementError::{
            InvalidSettings, Mutation, ProjectChanged, PublishFailed, Unavailable,
        };

        let mut published = self.published.lock().map_err(|_| Unavailable)?;
        // Keep the physical lock held across the commit, publication and reconciliation.
        let mut file = lock_user_settings().map_err(|_| Unavailable)?;
        let project = project_document().map_err(|_| Unavailable)?;
        let current = file.document().cloned().unwrap_or_default();
        if self.layers.ids.contains(change.0) {
            return Err(Mutation(StoreError::FlagOverride));
        }
        let mut draft = current.clone();
        let (provider_id, mutation) = change;
        provider_store::apply(
            &mut draft,
            project.as_ref(),
            provider_id,
            mutation,
            self.policy.valid_base_url,
            self.policy.protect_credential,
            |model| {
                catalog.is_some_and(|catalog| {
                    catalog.providers().iter().any(|provider| {
                        provider.id == provider_id && provider.models.iter().any(|id| id == model)
                    })
                })
            },
        )
        .map_err(Mutation)?;
        // An externally approved edit can already match the request on disk
        // while the deployed routes still reflect the previous snapshot.
        let effective = self
            .layers
            .deployment(draft.clone())
            .map_err(|_| InvalidSettings)?;
        if draft == current && published.document == effective && !published.publication_pending {
            return Ok(());
        }
        let declared = self
            .layers
            .declarations(&effective, &self.policy)
            .map_err(|_| Unavailable)?;
        let (default, registrations) = prepare(&effective).map_err(|_| InvalidSettings)?;
        if project != project_document().map_err(|_| Unavailable)? {
            return Err(ProjectChanged);
        }
        if let Err(error) = file.commit(draft) {
            if matches!(error, SettingsError::CommitUnconfirmed { .. }) {
                published.publication_pending = true;
            }
            return Err(Unavailable);
        }
        if publish(default, registrations).is_ok() {
            published.document = effective;
            published.declared = declared;
            published.publication_pending = false;
            return Ok(());
        }

        // Rebuild from the committed file, since the failed publication kept the old routes.
        published.publication_pending = true;
        if let Ok(Some(committed)) = file.read_committed()
            && let Ok(committed) = self.layers.deployment(committed)
            && let Ok((default, registrations)) = prepare(&committed)
            && let Ok(declared) = self.layers.declarations(&committed, &self.policy)
            && publish(default, registrations).is_ok()
        {
            published.document = committed;
            published.declared = declared;
            published.publication_pending = false;
        }
        Err(PublishFailed)
    }
}

pub(super) fn declarations(
    document: &Document,
    user_scope: bool,
    policy: &ProviderManagementPolicy,
) -> io::Result<DeclaredCandidates> {
    let mut candidates = provider_store::declared_candidates_with_profiles(
        document,
        |url| {
            (user_scope || parse_gateway_uri(url, false).is_some()) && (policy.valid_base_url)(url)
        },
        |name| {
            user_scope
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                && (policy.has_environment_credential)(name)
        },
        policy.profile_available,
    )
    .map_err(|_| io::Error::other("could not inspect provider settings"))?;
    for entry in candidates.providers.values_mut() {
        entry.read_only = !user_scope;
    }
    Ok(candidates)
}
