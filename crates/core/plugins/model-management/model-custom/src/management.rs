//! Publication of Settings-backed custom model registrations.

use crate::{
    ProviderRegistration,
    provider_store::{
        self, DeclaredCandidate, DeclaredCandidates, ProviderMutation, ProviderSummary, StoreError,
    },
};
use configuration_and_feature_flags_contracts::settings::{Document, SettingsError};
use core_contracts::{ModelRef, ModelRouteScope};
use std::{collections::BTreeMap, io, sync::Mutex};

/// Exclusive access to the user Settings for one publication transaction.
pub trait LockedProviderSettings {
    fn document(&self) -> Option<&Document>;
    fn commit(&mut self, draft: Document) -> Result<(), SettingsError>;
    fn read_committed(&self) -> Result<Option<Document>, SettingsError>;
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
        let published = self
            .published
            .lock()
            .map_err(|_| io::Error::other("provider publication is unavailable"))?;
        if let Some(project) = scope.and_then(|scope| published.projects.get(scope)) {
            if let Some(provider) = project.providers.get(&model.provider_id) {
                return Ok(provider.model_names.get(&model.model_id).cloned());
            }
            if project.legacy_provider_ids.contains(&model.provider_id) {
                return Ok(None);
            }
        }
        Ok(provider_store::model_display_name(
            &published.document,
            &model.provider_id,
            &model.model_id,
        )
        .map(str::to_owned))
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

    pub fn apply<L: LockedProviderSettings>(
        &self,
        lock_user_settings: impl FnOnce() -> Result<L, SettingsError>,
        project_document: impl Fn() -> Result<Option<Document>, SettingsError>,
        provider_id: &str,
        mutation: ProviderMutation,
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
        provider_store::apply(
            &mut draft,
            project.as_ref(),
            provider_id,
            mutation,
            self.policy.valid_base_url,
            self.policy.protect_credential,
        )
        .map_err(Mutation)?;
        if draft == current && !published.publication_pending {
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
    let mut declared = provider_store::declared_candidates_with_profiles(
        document,
        policy.valid_base_url,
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
    if !user_scope {
        for candidate in declared.providers.values_mut() {
            candidate.catalog.project = true;
            candidate.catalog.read_only = true;
            if candidate.catalog.credential_key == Some("apiKeyEnv") {
                candidate.catalog.credential_key = None;
                candidate.catalog.credential_env = None;
            }
        }
    }
    Ok(declared)
}
