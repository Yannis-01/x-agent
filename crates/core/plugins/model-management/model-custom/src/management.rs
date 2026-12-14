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
use zeroize::Zeroizing;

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
    policy: ProviderManagementPolicy,
    published: Mutex<PublishedSettings>,
}

struct PublishedSettings {
    document: Document,
    declared: DeclaredCandidates,
    projects: BTreeMap<ModelRouteScope, DeclaredCandidates>,
    publication_pending: bool,
}

impl ProviderManagement {
    pub fn new(document: Document, policy: ProviderManagementPolicy) -> io::Result<Self> {
        let declared = declarations(&document, true, &policy)?;
        Ok(Self {
            policy,
            published: Mutex::new(PublishedSettings {
                document,
                declared,
                projects: BTreeMap::new(),
                publication_pending: false,
            }),
        })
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
        let project = project_document().map_err(|_| Unavailable)?;
        provider_store::summaries(
            &published.document,
            project.as_ref(),
            self.policy.valid_base_url,
        )
        .map_err(Mutation)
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
                    let bytes = Zeroizing::new(serde_json::to_vec(document)?);
                    Ok(match connections.prepare_user(Some(bytes.as_slice()))? {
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
        if draft == current && published.document == current && !published.publication_pending {
            return Ok(());
        }
        let declared = declarations(&draft, true, &self.policy).map_err(|_| Unavailable)?;
        let (default, registrations) = prepare(&draft).map_err(|_| InvalidSettings)?;
        if project != project_document().map_err(|_| Unavailable)? {
            return Err(ProjectChanged);
        }
        if let Err(error) = file.commit(draft.clone()) {
            if matches!(error, SettingsError::CommitUnconfirmed { .. }) {
                published.publication_pending = true;
            }
            return Err(Unavailable);
        }
        if publish(default, registrations).is_ok() {
            published.document = draft;
            published.declared = declared;
            published.publication_pending = false;
            return Ok(());
        }

        // Rebuild from the committed file, since the failed publication kept the old routes.
        published.publication_pending = true;
        if let Ok(Some(committed)) = file.read_committed()
            && let Ok((default, registrations)) = prepare(&committed)
            && let Ok(declared) = declarations(&committed, true, &self.policy)
            && publish(default, registrations).is_ok()
        {
            published.document = committed;
            published.declared = declared;
            published.publication_pending = false;
        }
        Err(PublishFailed)
    }
}

fn declarations(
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
